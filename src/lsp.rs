//! `dtective lsp`: a language server that shows what the last build made of the devicetree
//! files it read, a Zephyr build's or a kernel build's `.dtb`. It runs next to dts-lsp and adds
//! what that lacks: the build's problems, hovers and inlay hints. It never builds; it reads the
//! build again when one finishes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::thread::spawn;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Sender, select, tick, unbounded};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types as lsp;
use serde_json::{Value, json};

use dtective::check::Severity;
use dtective::kconfig::Value as Setting;
use dtective::linux_binding::Shown;
use dtective::project::Project;
use dtective::report::{self, ProblemRow};
use dtective::source::{Layer, Node, Property, squash};
use dtective::{NAME, api, build, check, config, dtc, fix, kernel, linux_used, source};

/// A build that files can pick: its directory, or the `.dtb` of a kernel build, how to name it
/// and the sources it read.
struct Candidate {
    dir: PathBuf,
    name: String,
    board: String,
    built: Option<SystemTime>,
    read: HashSet<PathBuf>,
}

/// A build in use: the project once loaded, whether a load runs and whether another waits, the
/// time of its zephyr.dts when the last load began, the files given diagnostics and the sources
/// newer than the build when they were given.
#[derive(Default)]
struct Slot {
    p: Option<Project>,
    loading: bool,
    again: bool,
    dts: Option<SystemTime>,
    shown: HashSet<PathBuf>,
    stale: Vec<PathBuf>,
}

struct Server {
    out: Sender<Message>,
    done: Sender<(PathBuf, Result<Project, String>)>,
    cfg: config::Zephyr,
    folders: Vec<PathBuf>,
    /// The `dtective.builds` setting, which replaces the builds found in the folders.
    builds: Option<Vec<PathBuf>>,
    /// Whether the editor was told which `.dtb` files are served, for a file none of them read.
    told: bool,
    /// The `dtective.inlayHints` setting.
    hints: bool,
    /// The settings in the initialization options, which no settings or an empty table give back.
    init: Option<Value>,
    candidates: Vec<Candidate>,
    slots: HashMap<PathBuf, Slot>,
    /// Open documents by file: the URI the editor gave and the text.
    docs: HashMap<PathBuf, (lsp::Uri, String)>,
    /// The build of the last file opened, which files outside the folders keep.
    last: Option<PathBuf>,
    /// The build `dtective.useBuild` chose, for the files it read.
    chosen: Option<PathBuf>,
    /// The requests sent to the editor so far, for their ids.
    asked: i32,
    /// Whether the editor takes `workspace/inlayHint/refresh`.
    hint_refresh: bool,
    /// Whether the editor can create a file in a workspace edit.
    create: bool,
}

/// Serve the editor on `conn` until it says exit.
pub fn run(conn: Connection) -> anyhow::Result<()> {
    let sync = lsp::TextDocumentSyncKind::FULL;
    let caps = lsp::ServerCapabilities {
        text_document_sync: Some(lsp::TextDocumentSyncCapability::Kind(sync)),
        hover_provider: Some(lsp::HoverProviderCapability::Simple(true)),
        inlay_hint_provider: Some(lsp::OneOf::Left(true)),
        code_action_provider: Some(lsp::CodeActionProviderCapability::Options(
            lsp::CodeActionOptions {
                code_action_kinds: Some(vec![lsp::CodeActionKind::QUICKFIX]),
                ..Default::default()
            },
        )),
        execute_command_provider: Some(lsp::ExecuteCommandOptions {
            commands: vec!["dtective.useBuild".into()],
            ..Default::default()
        }),
        workspace: Some(lsp::WorkspaceServerCapabilities {
            workspace_folders: Some(lsp::WorkspaceFoldersServerCapabilities {
                supported: Some(true),
                change_notifications: Some(lsp::OneOf::Left(true)),
            }),
            file_operations: None,
        }),
        ..Default::default()
    };
    let init: lsp::InitializeParams =
        serde_json::from_value(conn.initialize(serde_json::to_value(caps)?)?)?;
    let (done, loaded) = unbounded();
    let mut s = Server {
        out: conn.sender.clone(),
        done,
        cfg: config::Zephyr::load_default()?,
        folders: (init.workspace_folders.iter().flatten())
            .filter_map(|w| path(&w.uri))
            .collect(),
        builds: None,
        told: false,
        hints: true,
        init: (init.initialization_options.as_ref()).map(|v| v.get(NAME).unwrap_or(v).clone()),
        candidates: Vec::new(),
        slots: HashMap::new(),
        docs: HashMap::new(),
        last: None,
        chosen: None,
        asked: 0,
        hint_refresh: (init.capabilities.workspace.as_ref())
            .and_then(|w| w.inlay_hint.as_ref()?.refresh_support)
            .unwrap_or(false),
        create: (init.capabilities.workspace.as_ref())
            .and_then(|w| w.workspace_edit.as_ref())
            .is_some_and(|e| {
                let ops = e.resource_operations.iter().flatten();
                e.document_changes == Some(true)
                    && ops
                        .into_iter()
                        .any(|o| *o == lsp::ResourceOperationKind::Create)
            }),
    };
    s.settings(None);
    let second = tick(Duration::from_secs(1));
    loop {
        select! {
            recv(conn.receiver) -> m => match m {
                Ok(Message::Request(r)) => s.request(r),
                Ok(Message::Notification(n)) if n.method == "exit" => return Ok(()),
                Ok(Message::Notification(n)) => s.notify(n),
                Ok(Message::Response(_)) => {}
                Err(_) => return Ok(()),
            },
            recv(loaded) -> l => {
                let (dir, p) = l?;
                s.loaded(dir, p);
            }
            recv(second) -> _ => s.tick(),
        }
    }
}

impl Server {
    /// Read the settings from `{"dtective": {...}}` or from the table itself. No settings, or an
    /// empty table, which Zed sends once the user removed the last one, give the initialization
    /// options back.
    fn settings(&mut self, v: Option<&Value>) {
        let v = v.map(|v| v.get(NAME).unwrap_or(v));
        let v = (v
            .filter(|v| v.as_object().is_none_or(|o| !o.is_empty()))
            .cloned())
        .or_else(|| self.init.clone())
        .unwrap_or_default();
        let base = self.folders.first().cloned().unwrap_or_default();
        self.builds = (v.get("builds").and_then(Value::as_array)).map(|b| {
            b.iter()
                .filter_map(Value::as_str)
                .map(|d| base.join(d))
                .collect()
        });
        self.hints = v.get("inlayHints").and_then(Value::as_bool).unwrap_or(true);
        self.told = false;
        for message in self.find() {
            self.send("window/logMessage", json!({"type": 2, "message": message}));
        }
    }

    /// Say once, for devicetree file `f` that no build read, which kernel `.dtb` files are
    /// served: one `.dtsi` is a source of many boards, and only those named are read.
    fn untold(&mut self, f: &Path) {
        let dtbs: Vec<String> = (self.candidates.iter())
            .filter(|c| dtb(&c.dir))
            .map(|c| file_name(&c.dir))
            .collect();
        if self.told || dtbs.is_empty() {
            return;
        }
        self.told = true;
        let message = format!(
            "{NAME} serves the sources of {}; {} is not one of them.",
            dtbs.join(", "),
            file_name(f)
        );
        self.send("window/showMessage", json!({"type": 3, "message": message}));
    }

    /// The candidates: the `dtective.builds` setting, else `build/` and `build-*/` in each
    /// folder; a sysbuild gives its default image, and a `.dtb` in the setting its kernel build.
    /// Gives why a `.dtb` named has no sources.
    fn find(&mut self) -> Vec<String> {
        let named = |d: &PathBuf| {
            let n = d.file_name().map(|n| n.to_string_lossy().into_owned());
            n.is_some_and(|n| n == "build" || n.starts_with("build-"))
        };
        let dirs = match &self.builds {
            Some(b) => b.clone(),
            None => (self.folders.iter())
                .flat_map(|w| fs::read_dir(w).into_iter().flatten().flatten())
                .map(|e| e.path())
                .filter(named)
                .collect(),
        };
        let mut unread = Vec::new();
        self.candidates = (dirs.iter())
            .filter_map(|d| {
                if dtb(d) {
                    return kernel_candidate(d)?.map_err(|e| unread.push(e)).ok();
                }
                let b = build::discover(d).ok()?;
                Some(Candidate {
                    name: dtective::slashed(b.dir.strip_prefix(d.parent()?).ok()?),
                    board: b.board.clone(),
                    built: mtime(&b.dts),
                    read: build::read(&b).iter().map(|f| real(f)).collect(),
                    dir: real(&b.dir),
                })
            })
            .collect();
        unread
    }

    fn inside(&self, f: &Path) -> bool {
        self.folders.iter().any(|w| f.starts_with(w))
    }

    /// The build for file `f`: the one chosen, else for a file outside the folders the last
    /// one, else the newest; each only when it read `f`. A C file takes the first of these
    /// that is loaded and compiled it, else the first: the chosen, the last, then the newest,
    /// never a kernel build's `.dtb`.
    fn pick(&self, f: &Path) -> Option<PathBuf> {
        if !devicetree(f) {
            let mut all: Vec<&Candidate> = self.candidates.iter().collect();
            all.sort_by_key(|c| std::cmp::Reverse(c.built));
            let mut order = (self.chosen.iter().chain(&self.last))
                .chain(all.iter().map(|c| &c.dir))
                .filter(|d| !dtb(d));
            let compiled = |d: &&PathBuf| {
                let p = self.slots.get(*d).and_then(|s| s.p.as_ref()?.index());
                p.is_some_and(|i| i.compiled(f))
            };
            let first = order.clone().next();
            return order.find(compiled).or(first).cloned();
        }
        let reads =
            |d: &&PathBuf| (self.candidates.iter()).any(|c| c.dir == **d && c.read.contains(f));
        let outside = self.last.as_ref().filter(|_| !self.inside(f));
        let newest = (self.candidates.iter())
            .filter(|c| c.read.contains(f))
            .max_by_key(|c| c.built)
            .map(|c| &c.dir);
        (self.chosen.as_ref().filter(reads))
            .or(outside.filter(reads))
            .or(newest)
            .cloned()
    }

    /// Load build `dir` on a thread, or again once the load running is done.
    fn load(&mut self, dir: PathBuf) {
        let slot = self.slots.entry(dir.clone()).or_default();
        if slot.loading {
            slot.again = true;
            return;
        }
        slot.loading = true;
        slot.dts = mtime(&tree(&dir));
        let (cfg, done) = (self.cfg.clone(), self.done.clone());
        spawn(move || {
            let p = std::panic::catch_unwind(|| {
                let mut p = Project::open(&dir, None, &cfg).map_err(|e| format!("{e:#}"))?;
                p.scan();
                linux_used::load(&mut p);
                p.check_all();
                // A kernel tree's bindings and its search for drivers, so hovers do not wait.
                if p.drivers.is_some() {
                    p.kinds();
                    let n = p.merged.walk().find(|n| n.compatibles().next().is_some());
                    n.map(|n| report::kconfig(&p, n));
                }
                Ok(p)
            });
            let _ = done.send((
                dir.clone(),
                p.unwrap_or_else(|_| Err(format!("{}: loading panicked", dtective::slashed(&dir)))),
            ));
        });
    }

    fn loaded(&mut self, dir: PathBuf, p: Result<Project, String>) {
        let slot = self.slots.entry(dir.clone()).or_default();
        let again = std::mem::take(&mut slot.again);
        slot.loading = false;
        match p {
            Ok(p) => {
                let why = (p.no_origins.as_ref()).map(|w| {
                    format!("{w}; the tree is read from the blob, without file:line origins")
                });
                slot.p = Some(p);
                if let Some(message) = why {
                    self.send("window/logMessage", json!({"type": 2, "message": message}));
                }
            }
            Err(e) => self.send("window/logMessage", json!({"type": 1, "message": e})),
        }
        if again {
            self.load(dir.clone());
        }
        self.find();
        self.publish(&dir);
    }

    /// Once a second: drop a build that was deleted, load a build again once it is rebuilt, or
    /// once its zephyr.dts changes after a load failed, and say which sources are newer than
    /// their build. A build that is loading waits for the load, which publishes the new tree.
    fn tick(&mut self) {
        // A deleted build takes its diagnostics with it; the files it served pick again.
        let gone: Vec<PathBuf> = self.slots.keys().filter(|d| !d.exists()).cloned().collect();
        for d in &gone {
            let shown = self.slots.remove(d).map(|s| s.shown).unwrap_or_default();
            shown.iter().for_each(|f| self.diagnose(f, Vec::new()));
            self.chosen.take_if(|c| c == d);
            self.last.take_if(|c| c == d);
        }
        if !gone.is_empty() {
            self.find();
            self.refresh();
            self.docs.keys().for_each(|f| self.tell(f));
        }
        let mut again = Vec::new();
        for (dir, s) in &mut self.slots {
            let Some(p) = &mut s.p else {
                if !s.loading && mtime(&tree(dir)) != s.dts {
                    again.push((dir.clone(), true));
                }
                continue;
            };
            if p.watch.due() && p.watch.look().is_some() {
                again.push((dir.clone(), true));
            } else if !s.loading && stale(p) != s.stale {
                again.push((dir.clone(), false));
            }
        }
        for (dir, rebuilt) in again {
            match rebuilt {
                true => self.load(dir),
                false => self.publish(&dir),
            }
        }
    }

    /// The diagnostics of build `dir` for every devicetree file it read and picks it, an info
    /// line on those newer than the build; then the build of each open document it serves.
    fn publish(&mut self, dir: &Path) {
        let Some(Some(p)) = self.slots.get(dir).map(|s| &s.p) else {
            return;
        };
        let stale = stale(p);
        let rows: Vec<(PathBuf, ProblemRow)> = (report::problems(p).rows.into_iter())
            .map(|r| (real(&r.file), r))
            .collect();
        let dt = |f: &&Path| devicetree(f);
        let mut shown = HashSet::new();
        for f in p.built.files().into_iter().filter(dt).map(real) {
            if self.pick(&f).as_deref() != Some(dir) {
                continue;
            }
            let text = self.text(&f);
            let mut found: Vec<_> = (rows.iter())
                .filter(|(file, _)| *file == f)
                .map(|(_, r)| diagnostic(r, &text))
                .collect();
            if stale.contains(&f) {
                found.push(lsp::Diagnostic {
                    severity: Some(lsp::DiagnosticSeverity::INFORMATION),
                    source: Some(NAME.into()),
                    message: format!(
                        "The build is older than this file. Rebuild to refresh what {NAME} shows."
                    ),
                    ..Default::default()
                });
            }
            self.diagnose(&f, found);
            shown.insert(f);
        }
        let slot = self.slots.get_mut(dir).expect("a slot");
        let old = std::mem::replace(&mut slot.shown, shown);
        slot.stale = stale;
        // A file that another build shows now keeps what that build gave it.
        let elsewhere = |f: &&PathBuf| self.slots.values().any(|s| s.shown.contains(*f));
        for f in old.iter().filter(|f| !elsewhere(f)) {
            self.diagnose(f, Vec::new());
        }
        let open: Vec<PathBuf> = self.docs.keys().cloned().collect();
        for f in open.iter().filter(|f| self.pick(f).as_deref() == Some(dir)) {
            self.tell(f);
        }
        // The editor asked for hints before the build was loaded; it asks again on this.
        if !self.hint_refresh {
            return;
        }
        self.asked += 1;
        let r = Request::new(self.asked.into(), "workspace/inlayHint/refresh".into(), ());
        let _ = self.out.send(r.into());
    }

    fn diagnose(&self, f: &Path, diagnostics: Vec<lsp::Diagnostic>) {
        let uri = self.uri(f);
        let params = lsp::PublishDiagnosticsParams {
            uri,
            diagnostics,
            version: None,
        };
        self.send("textDocument/publishDiagnostics", params);
    }

    /// Say which build serves open file `f` and the others that read it, for a status bar:
    /// `dtective/build` with the build's directory, name and board, and whether `f` is newer;
    /// `null` for the build when none serves `f`.
    fn tell(&self, f: &Path) {
        let dir = self.pick(f);
        let slot = dir.as_ref().and_then(|d| self.slots.get(d));
        let stale = slot.is_some_and(|s| s.stale.iter().any(|s| s == f));
        let builds: Vec<Value> = (self.candidates.iter())
            .filter(|c| c.read.contains(f))
            .map(|c| json!({"dir": c.dir, "name": c.name, "board": c.board}))
            .collect();
        let this = builds.iter().find(|b| b["dir"] == json!(dir));
        let params = json!({"uri": self.uri(f), "build": this, "stale": stale, "builds": builds});
        self.send(&format!("{NAME}/build"), params);
    }

    fn send(&self, method: &str, params: impl serde::Serialize) {
        let n = Notification::new(method.into(), params);
        let _ = self.out.send(n.into());
    }

    /// The URI the editor opened `f` by, else one made from the path.
    fn uri(&self, f: &Path) -> lsp::Uri {
        self.docs.get(f).map_or_else(|| uri(f), |d| d.0.clone())
    }

    /// The text of `f` as the editor has it, else as it is on disk.
    fn text(&self, f: &Path) -> String {
        match self.docs.get(f) {
            Some(d) => d.1.clone(),
            None => fs::read_to_string(f).unwrap_or_default(),
        }
    }

    /// The loaded project of the build that `f` picks.
    fn project(&self, f: &Path) -> Option<&Project> {
        self.slots.get(&self.pick(f)?)?.p.as_ref()
    }

    fn notify(&mut self, n: Notification) {
        let v = &n.params;
        let doc = serde_json::from_value(v["textDocument"]["uri"].clone());
        let f = doc.as_ref().ok().and_then(path);
        match (n.method.as_str(), f) {
            ("textDocument/didOpen", Some(f)) => {
                let text = v["textDocument"]["text"].as_str().unwrap_or_default();
                self.docs
                    .insert(f.clone(), (doc.expect("a URI"), text.into()));
                self.find();
                if let Some(dir) = self.pick(&f) {
                    if devicetree(&f) {
                        self.last = Some(dir.clone());
                    }
                    self.serve(dir);
                } else if devicetree(&f) {
                    self.untold(&f);
                }
            }
            ("textDocument/didChange", Some(f)) => {
                let text = v["contentChanges"].as_array().and_then(|c| c.last());
                let text = text.and_then(|c| c["text"].as_str());
                if let (Some(d), Some(text)) = (self.docs.get_mut(&f), text) {
                    d.1 = text.into();
                }
            }
            ("textDocument/didClose", Some(f)) => _ = self.docs.remove(&f),
            ("workspace/didChangeConfiguration", _) => {
                self.settings(v.get("settings"));
                self.refresh();
            }
            ("workspace/didChangeWorkspaceFolders", _) => {
                let folders = |k: &str| -> Vec<PathBuf> {
                    let w = serde_json::from_value(v["event"][k].clone());
                    let w: Vec<lsp::WorkspaceFolder> = w.unwrap_or_default();
                    w.iter().filter_map(|w| path(&w.uri)).collect()
                };
                let gone = folders("removed");
                self.folders.retain(|w| !gone.contains(w));
                self.folders.extend(folders("added"));
                self.find();
                self.refresh();
            }
            _ => {}
        }
    }

    /// Give the results of build `dir` again, or load it.
    fn serve(&mut self, dir: PathBuf) {
        match self.slots.get(&dir) {
            Some(s) if s.p.is_some() || s.loading => self.publish(&dir),
            _ => self.load(dir),
        }
    }

    /// Serve the builds the open documents pick now.
    fn refresh(&mut self) {
        let picked: HashSet<PathBuf> = self.docs.keys().filter_map(|f| self.pick(f)).collect();
        picked.into_iter().for_each(|dir| self.serve(dir));
    }

    fn request(&mut self, r: Request) {
        let result = match r.method.as_str() {
            "shutdown" => Ok(Value::Null),
            "textDocument/hover" => {
                let h = serde_json::from_value::<lsp::HoverParams>(r.params);
                h.map(|h| json!(self.hover(h.text_document_position_params)))
            }
            "textDocument/inlayHint" => {
                let h = serde_json::from_value::<lsp::InlayHintParams>(r.params);
                h.map(|h| json!(self.inlay(h)))
            }
            "textDocument/codeAction" => {
                let a = serde_json::from_value::<lsp::CodeActionParams>(r.params);
                a.map(|a| json!(self.actions(a)))
            }
            "workspace/executeCommand" => {
                let c = serde_json::from_value::<lsp::ExecuteCommandParams>(r.params);
                c.map(|c| {
                    let dir = c.arguments.first().and_then(Value::as_str);
                    self.chosen = dir.map(|d| real(Path::new(d)));
                    self.refresh();
                    Value::Null
                })
            }
            m => {
                let e = Response::new_err(r.id, ErrorCode::MethodNotFound as i32, m.into());
                let _ = self.out.send(e.into());
                return;
            }
        };
        let response = match result {
            Ok(v) => Response::new_ok(r.id, v),
            Err(e) => Response::new_err(r.id, ErrorCode::InvalidParams as i32, e.to_string()),
        };
        let _ = self.out.send(response.into());
    }

    fn hover(&self, at: lsp::TextDocumentPositionParams) -> Option<lsp::Hover> {
        let f = path(&at.text_document.uri)?;
        let p = self.project(&f)?;
        let line = at.position.line as usize + 1;
        let (node, prop, line) = match devicetree(&f) {
            true => p.at(&f, line).map(|w| (w.node, w.property, Some(line)))?,
            false => {
                let text = self.text(&f);
                let l = text.lines().nth(line - 1)?;
                let col = (l.char_indices())
                    .scan(0, |u, (i, c)| {
                        Some((i, std::mem::replace(u, *u + c.len_utf16())))
                    })
                    .find(|(_, u)| *u as u32 >= at.position.character)
                    .map_or(l.len(), |(i, _)| i);
                match api::c_at(p, &text, line - 1, col)? {
                    (api::Named::Node(node), prop) => (node, prop, None),
                    (api::Named::Each(each), prop) => {
                        return Some(markdown(each_hover(p, &each, prop.as_deref(), &f)));
                    }
                }
            }
        };
        let n = p.merged.find_path(&node)?;
        let value = match &prop {
            Some(prop) => prop_hover(p, n, prop, &f),
            None => {
                let name = (self.candidates.iter())
                    .find(|c| Some(&c.dir) == p.build().map(|b| &b.dir) || c.dir == p.dts)
                    .map_or("", |c| c.name.as_str());
                node_hover(p, n, &f, line, name)
            }
        };
        Some(markdown(value))
    }

    /// A quick fix for each problem on the lines of `a` that has an exact fix: the text `f` writes
    /// into the application's overlay, as one edit of the lines that change, or a new overlay
    /// when missing if the editor can create files. Problems with the same fix share one action,
    /// and a fix that changes nothing gets none, nor does an overlay outside the application.
    // lsp-types keys `changes` by `Uri`, which it never mutates.
    #[allow(clippy::mutable_key_type)]
    fn actions(&self, a: lsp::CodeActionParams) -> Vec<lsp::CodeAction> {
        let f = path(&a.text_document.uri).filter(|f| devicetree(f));
        let Some((f, p)) = f.and_then(|f| Some((f.clone(), self.project(&f)?))) else {
            return Vec::new();
        };
        let Some(b) = p.build() else {
            return Vec::new();
        };
        let overlay = build::edit_overlay(b);
        if !build::in_app(b, &overlay) {
            return Vec::new();
        }
        let open = self.docs.get(&real(&overlay)).map(|d| Ok(d.1.clone()));
        let old = match open.unwrap_or_else(|| fs::read_to_string(&overlay)) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.create => None,
            Err(_) => return Vec::new(),
        };
        let (uri, name) = (self.uri(&real(&overlay)), file_name(&overlay));
        let text = self.text(&f);
        let mut out: Vec<lsp::CodeAction> = Vec::new();
        for r in report::problems(p)
            .rows
            .iter()
            .filter(|r| real(&r.file) == f)
        {
            let d = diagnostic(r, &text);
            let here =
                d.range.start.line <= a.range.end.line && d.range.end.line >= a.range.start.line;
            let Some(edit) = r.edit.as_ref().filter(|_| here) else {
                continue;
            };
            let was = old.as_deref().unwrap_or_default();
            let Some(new) = fix::fixed(&p.merged, &r.node, edit, was).filter(|n| n != was) else {
                continue;
            };
            let mut title = match edit {
                check::Edit::Enable(n) => {
                    let n = p.merged.find_path(n).map_or(n.as_str(), check::who);
                    format!("Enable {n} in {name}")
                }
                check::Edit::Rename { from, to } => format!("Rename {from} to {to} in {name}"),
            };
            let edit = match &old {
                Some(old) => {
                    let changes = HashMap::from([(uri.clone(), vec![change(old, &new)])]);
                    lsp::WorkspaceEdit::new(changes)
                }
                None => {
                    title += ", a new overlay: configure the build again";
                    let create = lsp::CreateFile {
                        uri: uri.clone(),
                        options: None,
                        annotation_id: None,
                    };
                    let insert = lsp::TextDocumentEdit {
                        text_document: lsp::OptionalVersionedTextDocumentIdentifier {
                            uri: uri.clone(),
                            version: None,
                        },
                        edits: vec![lsp::OneOf::Left(change("", &new))],
                    };
                    lsp::WorkspaceEdit {
                        document_changes: Some(lsp::DocumentChanges::Operations(vec![
                            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Create(create)),
                            lsp::DocumentChangeOperation::Edit(insert),
                        ])),
                        ..Default::default()
                    }
                }
            };
            match out.iter_mut().find(|a| a.edit.as_ref() == Some(&edit)) {
                Some(a) => a.diagnostics.get_or_insert_default().push(d),
                None => out.push(lsp::CodeAction {
                    title,
                    kind: Some(lsp::CodeActionKind::QUICKFIX),
                    diagnostics: Some(vec![d]),
                    edit: Some(edit),
                    ..Default::default()
                }),
            }
        }
        out
    }

    fn inlay(&self, h: lsp::InlayHintParams) -> Vec<lsp::InlayHint> {
        let Some(f) = path(&h.text_document.uri) else {
            return Vec::new();
        };
        let wanted = self.hints && self.inside(&f) && devicetree(&f);
        let Some(p) = self.project(&f).filter(|_| wanted) else {
            return Vec::new();
        };
        let text = self.text(&f);
        let lines: Vec<&str> = text.lines().collect();
        let end = (h.range.end.line as usize + 1).min(lines.len());
        let found = hints(p, &f, h.range.start.line as usize + 1..=end);
        (found.into_iter())
            .map(|(line, label)| lsp::InlayHint {
                position: lsp::Position::new(line as u32 - 1, utf16(lines[line - 1])),
                label: lsp::InlayHintLabel::String(label),
                kind: None,
                text_edits: None,
                tooltip: None,
                padding_left: Some(true),
                padding_right: None,
                data: None,
            })
            .collect()
    }
}

/// Problem `r` on its line of `text`: the needle underlined, else the whole line. The places in
/// this file read as lines, and the fix follows the reason.
fn diagnostic(r: &ProblemRow, text: &str) -> lsp::Diagnostic {
    let row = r.line.saturating_sub(1);
    let line = text.lines().nth(row).unwrap_or_default();
    let start = line.len() - line.trim_start().len();
    let found = (!r.needle.is_empty())
        .then(|| line.find(&r.needle))
        .flatten();
    let (a, b) = found.map_or((start, line.trim_end().len()), |i| (i, i + r.needle.len()));
    let at = |i: usize| lsp::Position::new(row as u32, utf16(&line[..i]));
    let here = r.place.rsplit_once(':').map_or("", |(f, _)| f);
    let lines = |s: &str| s.replace(&format!("{here}:"), "line ");
    let fix = lines(&r.fix);
    let fix = fix
        .strip_suffix(&format!(", at line {}", r.line))
        .unwrap_or(&fix);
    let mut c = fix.chars();
    let mut fix: String = (c.next().into_iter())
        .flat_map(char::to_uppercase)
        .chain(c)
        .collect();
    if !fix.is_empty() && !fix.ends_with('.') {
        fix.push('.');
    }
    lsp::Diagnostic {
        range: lsp::Range::new(at(a), at(b)),
        severity: Some(match r.severity {
            Severity::Error => lsp::DiagnosticSeverity::ERROR,
            Severity::Warning => lsp::DiagnosticSeverity::WARNING,
            Severity::Note => lsp::DiagnosticSeverity::INFORMATION,
        }),
        source: Some(NAME.into()),
        message: format!("{}\n{} {fix}", r.message, lines(&r.why)),
        ..Default::default()
    }
}

/// The node's driver: its source as Context lists it, its `SYMBOL=value` and whether it is
/// built; `None` without one. On a kernel tree, the first driver Context lists, the symbol of the
/// first driver that has one, and built as Context says, `None` when it does not.
fn driver(p: &Project, n: &Node) -> Option<(Option<report::Item>, String, Option<bool>)> {
    let value = |name: &str, v: &Setting| match v {
        Setting::Set { value, .. } => format!("{name}={value}"),
        _ => format!("{name}=n"),
    };
    let setting = |s: &report::Symbol| value(&s.name, &s.value);
    let first = || {
        let c = report::context(p, n, &p.uses_of(n));
        let s = (c.sections.into_iter()).find(|s| s.title == "implemented by")?;
        s.groups.into_iter().flat_map(|g| g.items).next()
    };
    let k = report::kconfig(p, n);
    if let Some(k) = k.kernel {
        let source = first()?;
        // A module is built; a build that compiled nothing does not tell.
        let built = match source.note.as_str() {
            _ if !source.parts.is_empty() => Some(true),
            n if n.starts_with("built") => Some(true),
            n if n.starts_with("not built") => Some(false),
            _ => None,
        };
        let setting = (k.symbols.first()).map_or(String::new(), |s| value(&s.name, &s.value));
        return Some(((built != Some(false)).then_some(source), setting, built));
    }
    let (setting, built) = (k.drivers.into_iter()).find_map(|d| match d {
        report::Driver::Built { symbol, .. } => Some((setting(&symbol), true)),
        report::Driver::NotBuilt { name, symbol, .. } => {
            Some((symbol.map_or(name, |s| setting(&s)), false))
        }
        _ => None,
    })?;
    Some((built.then(first).flatten(), setting, Some(built)))
}

/// The status of a node with its dot: `● okay`, `○ disabled`.
fn status(n: &Node) -> String {
    let dot = if n.status() == "okay" { '●' } else { '○' };
    format!("{dot} {}", n.status())
}

/// Hover on 1-based `line` of file `f`, which writes node `n`, in build `name`; without a line,
/// in C, "Open in dtective" opens the last block that writes it.
fn node_hover(p: &Project, n: &Node, f: &Path, line: Option<usize>, name: &str) -> String {
    let mut out = md(&n.path);
    if let Some(l) = n.labels.first() {
        out += &format!("&nbsp;&nbsp;&{}", md(l));
    }
    out += &format!("  \n{}", status(n));
    out.extend(n.compatibles().next().map(|c| format!(" · {}", md(c))));
    let kind = p.kinds().get(&n.path);
    out.extend(kind.map(|k| format!(" · {}", md(&k.word))));
    if let Some((source, setting, built)) = driver(p, n) {
        let state = built.map(|b| if b { "built" } else { "not built" }.to_string());
        let source = source.map(|s| link(&md(&s.what), &s.file, s.line));
        let what: Vec<String> = source.into_iter().chain(state).collect();
        let setting = Some(setting).filter(|s| !s.is_empty());
        let setting = setting.map_or(String::new(), |s| format!(" ({s})"));
        out += &format!("\n\nDriver&nbsp;&nbsp;{}{setting}", what.join(", "));
    }
    out += "\n\nWritten by";
    let mut last = (f.to_path_buf(), 1);
    for l in report::sources(p, n).layers {
        last = (l.file.clone(), l.line);
        let at = match real(&l.file) == f {
            true => format!("this file:{}", l.line),
            false => format!("{}:{}", file_name(&l.file), l.line),
        };
        let names: Vec<&str> = l.added.iter().map(|w| short(&w.name)).collect();
        let mut what = match names.len() {
            0..=4 => names.join(", "),
            n => format!("{}, …, {}", names[..3].join(", "), names[n - 1]),
        };
        let sep = if what.is_empty() { "" } else { ", " };
        match (l.changed.as_slice(), l.deleted.as_slice()) {
            ([], []) => {}
            ([w], []) => {
                let new = w.new.as_deref().unwrap_or_default();
                what += &format!("{}{} → {new}", sep.replace(", ", "  "), short(&w.name));
            }
            (c, d) => what += &format!("{sep}{} changed", c.len() + d.len()),
        }
        let what = md(&what).replace("  ", "&nbsp;&nbsp;");
        out += &format!(
            "  \n&nbsp;&nbsp;{}&nbsp;&nbsp;{what}",
            link(&at, &l.file, Some(l.line))
        );
    }
    let c = report::context(p, n, &p.uses_of(n));
    let users: Vec<String> = (c.sections.into_iter())
        .filter(|s| s.title != "implemented by" && !s.title.contains("devicetree dependency"))
        .filter(|s| s.title != "referenced by" && s.title != "fallbacks")
        .flat_map(|s| s.groups.into_iter().flat_map(|g| g.items))
        .filter(|i| i.mark != report::Mark::NotRun)
        .filter(|i| {
            !i.file
                .ancestors()
                .any(|d| d.join("CMakeCache.txt").is_file())
        })
        .map(|i| {
            let at = file_name(&i.file) + &i.line.map(|l| format!(":{l}")).unwrap_or_default();
            link(&md(&at), &i.file, i.line)
        })
        .collect();
    if !users.is_empty() {
        out += &format!("\n\nUsed by&nbsp;&nbsp;{}", users.join(" · "));
    }
    let (file, line) = line.map_or(last, |l| (f.to_path_buf(), l));
    let build = p
        .build()
        .map(|b| &b.dir)
        .or((!p.zephyr()).then_some(&p.dts));
    let args = json!([{"build": build, "file": file, "line": line}]);
    let open = format!("command:{NAME}.open?{}", encode(&args.to_string()));
    out + &format!("  \n[Open in {NAME}]({open})&nbsp;&nbsp;build {}", md(name))
}

/// A hover of Markdown `value`.
fn markdown(value: String) -> lsp::Hover {
    let kind = lsp::MarkupKind::Markdown;
    lsp::Hover {
        contents: lsp::HoverContents::Markup(lsp::MarkupContent { kind, value }),
        range: None,
    }
}

/// Each value of property `prop` of node `n` in build order, as its file writes it, with the
/// file and line; `deleted` for a `/delete-property/`.
fn writes(p: &Project, n: &Node, prop: &str) -> Vec<(String, PathBuf, usize)> {
    (layers(p, &n.path).iter())
        .flat_map(|l| {
            let set = (l.props.iter().filter(|q| q.name == prop)).filter_map(|q| {
                let o = q.origin.as_ref()?;
                Some((written(p, q), o.file.clone(), o.line))
            });
            let gone = (l.deleted.iter().filter(|d| *d == prop))
                .map(|_| ("deleted".to_string(), l.file.clone(), l.line));
            set.chain(gone).collect::<Vec<_>>()
        })
        .collect()
}

/// A link to `line` of `file`, named `this file:line` in file `f`, else by the file's name.
fn place(file: &Path, line: usize, f: &Path) -> String {
    let at = match real(file) == f {
        true => format!("this file:{line}"),
        false => format!("{}:{line}", file_name(file)),
    };
    link(&at, file, Some(line))
}

/// What the binding of node `n` says of property `prop`, as `required, int`, and its file; on
/// a kernel tree, its schema's.
fn spec(p: &Project, n: &Node, prop: &str) -> Option<(String, PathBuf)> {
    let b = match p.zephyr() {
        true => p.node_binding(n)?,
        false => {
            let chain = p.merged.chain(&p.merged.path_at(n.row));
            let (n, above) = chain.split_last()?;
            match p.linux_bindings()?.of(n, above)? {
                Shown::Schema(f) => f.binding.clone(),
                Shown::Legacy(_) => return None,
            }
        }
    };
    let spec = b.properties.get(prop)?;
    let required = spec.required.then_some("required");
    let parts: Vec<&str> = (required.into_iter()).chain(spec.kind.as_deref()).collect();
    Some((parts.join(", "), b.path.clone()))
}

/// Hover on a line that writes property `prop` of node `n`, in file `f`: each value in build
/// order, the one that wins, which may be a deletion, and what the binding says.
fn prop_hover(p: &Project, n: &Node, prop: &str, f: &Path) -> String {
    let writes = writes(p, n, prop);
    let last = writes.len().saturating_sub(1);
    let final_value = writes.last().map_or("", |w| w.0.as_str());
    let mut out = match final_value {
        "" => md(prop),
        "deleted" => md(&format!("{prop} deleted")),
        v => md(&format!("{prop} = {v}")),
    };
    out += "&nbsp;&nbsp;&nbsp;(final)";
    for (i, (value, file, line)) in writes.iter().enumerate() {
        let wins = if i == last {
            "&nbsp;&nbsp;&nbsp;wins"
        } else {
            ""
        };
        let at = place(file, *line, f);
        out += &format!("  \n&nbsp;&nbsp;{}&nbsp;&nbsp;{at}{wins}", md(value));
    }
    if let Some((parts, file)) = spec(p, n, prop) {
        let sep = if parts.is_empty() { "" } else { ", " };
        out += &format!(
            "  \nBinding: {}",
            md(&format!("{parts}{sep}{}", file_name(&file)))
        );
    }
    out
}

/// The nodes a hover on a macro lists per call before it counts the rest.
const EACH: usize = 20;

/// Hover in C on a macro that runs for the nodes of `each`, in file `f`: per call that runs it,
/// the value of `prop` on the first [`EACH`] nodes with a link to the line that writes it, else
/// the nodes with links to their blocks; and what the binding says when the nodes share it.
fn each_hover(p: &Project, each: &[api::Each], prop: Option<&str>, f: &Path) -> String {
    let (mut out, mut specs) = (Vec::new(), Vec::new());
    for e in each {
        let what = match prop {
            Some(x) => format!("{}, for each {}", md(x), md(&e.what)),
            None => md(&format!("Each {}", e.what)),
        };
        let at = link(&format!("line {}", e.line), f, Some(e.line));
        out.push(format!("{what}&nbsp;&nbsp;&nbsp;({}, {at})", md(&e.call)));
        let nodes: Vec<&Node> = e
            .nodes
            .iter()
            .filter_map(|n| p.merged.find_path(n))
            .collect();
        for n in nodes.iter().take(EACH) {
            let mut cells = vec![md(&n.name)];
            cells.extend(n.labels.first().map(|l| format!("&{}", md(l))));
            let Some(x) = prop else {
                let last = report::sources(p, n).layers.pop();
                cells.extend(last.map(|l| place(&l.file, l.line, f)));
                out.push(format!("&nbsp;&nbsp;{}", cells.join("&nbsp;&nbsp;")));
                continue;
            };
            specs.push(spec(p, n, x));
            match writes(p, n, x).pop().filter(|w| w.0 != "deleted") {
                None => cells.push("not set".into()),
                Some((v, file, line)) => {
                    let header = api::value(p, n, x).filter(|h| !v.is_empty() && !same(&v, h));
                    let v = match header {
                        Some(h) => format!("{v} = {h}"),
                        None if v.is_empty() => "true".into(),
                        None => v,
                    };
                    cells.push(md(&v));
                    cells.push(place(&file, line, f));
                }
            }
            out.push(format!("&nbsp;&nbsp;{}", cells.join("&nbsp;&nbsp;")));
        }
        if nodes.len() > EACH {
            out.push(format!("&nbsp;&nbsp;… {} more", nodes.len() - EACH));
        }
    }
    if let Some(Some((parts, _))) = specs.first().filter(|s| specs.iter().all(|t| t == *s)) {
        out.push(format!("Binding: {}", md(parts)));
    }
    out.join("  \n")
}

/// Whether value `a` as a devicetree file writes it holds the same numbers or words as `b` as
/// the generated header gives it: `<0x1>` and `1`, `<1 2>` and `{1, 2}`.
fn same(a: &str, b: &str) -> bool {
    let words = |s: &str| {
        (s.split(|c: char| c.is_whitespace() || "<>{},".contains(c)))
            .filter(|w| !w.is_empty())
            .map(|w| match w.strip_prefix("0x") {
                Some(h) => u64::from_str_radix(h, 16).map_or(w.to_string(), |v| v.to_string()),
                None => w.to_string(),
            })
            .collect::<Vec<_>>()
    };
    words(a) == words(b)
}

/// The inlay hints of the 1-based `lines` of file `f`: a node's status and driver on the line
/// that opens its block, and on a property's line the earlier value it changes or keeps, or the
/// later line that overrides it.
fn hints(p: &Project, f: &Path, lines: RangeInclusive<usize>) -> Vec<(usize, String)> {
    let mut nodes: Vec<String> = Vec::new();
    for line in lines.clone() {
        let w = p.at(f, line).map(|w| w.node);
        if let Some(w) = w.filter(|w| !nodes.contains(w)) {
            nodes.push(w);
        }
    }
    let mut out = Vec::new();
    for path in nodes {
        let Some(n) = p.merged.find_path(&path) else {
            continue;
        };
        let layers = layers(p, &path);
        for (i, l) in layers
            .iter()
            .enumerate()
            .filter(|(_, l)| real(&l.file) == f)
        {
            if path != "/" && lines.contains(&l.line) {
                out.push((l.line, node_hint(p, n)));
            }
            for q in &l.props {
                let Some(o) = q.origin.as_ref().filter(|o| lines.contains(&o.line)) else {
                    continue;
                };
                out.extend(prop_hint(p, &layers, i, q).map(|h| (o.line, h)));
            }
        }
    }
    out
}

/// `● okay · input_tsc_keys.c · INPUT_STM32_TSC_KEYS=y`, `● okay · no driver built`,
/// `○ disabled`.
fn node_hint(p: &Project, n: &Node) -> String {
    let status = status(n);
    if n.status() != "okay" || n.compatibles().next().is_none() {
        return status;
    }
    match driver(p, n) {
        Some((source, setting, built)) if built != Some(false) => {
            let file = source.map(|s| format!(" · {}", file_name(&s.file)));
            let setting = Some(setting).filter(|s| !s.is_empty());
            let setting = setting.map_or(String::new(), |s| format!(" · {s}"));
            format!("{status}{}{setting}", file.unwrap_or_default())
        }
        // An AMBA device is matched by the id it reads at boot, and a search can still run.
        None if !p.zephyr()
            && (n.compatibles().any(|c| c == "arm,primecell")
                || !report::context(p, n, &p.uses_of(n)).notes.is_empty()) =>
        {
            status
        }
        _ => format!("{status} · no driver built"),
    }
}

/// `overridden in f:l` when a later block sets another value, else `was <v>, f:l` after an
/// earlier block's value; a status that repeats one is `already okay in f:l`.
fn prop_hint<'a>(p: &Project, layers: &'a [Layer], i: usize, q: &Property) -> Option<String> {
    let same = |a: &Property| squash(&a.raw) == squash(&q.raw);
    let named = |l: &'a Layer| {
        l.props
            .iter()
            .filter(|a| a.name == q.name)
            .collect::<Vec<_>>()
    };
    let place = |a: &Property| {
        let o = a.origin.as_ref()?;
        Some(format!("{}:{}", file_name(&o.file), o.line))
    };
    let later = layers[i + 1..].iter().flat_map(named).find(|a| !same(a));
    if let Some(a) = later {
        return Some(format!("overridden in {}", place(a)?));
    }
    let before = layers[..i].iter().rev().find_map(|l| named(l).pop())?;
    let mut was = written(p, before);
    let pinctrl = q.name.strip_prefix("pinctrl-");
    if pinctrl.is_some_and(|n| n.parse::<usize>().is_ok()) {
        let pins = was.matches('&').count();
        was = format!("{pins} pin{}", if pins == 1 { "" } else { "s" });
    }
    let string = was.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
    if let Some(s) = string.filter(|s| !s.contains('"')) {
        was = s.to_string();
    }
    match same(before) {
        true if q.name == "status" => Some(format!("already {was} in {}", place(before)?)),
        true => None,
        false => Some(format!("was {was}, {}", place(before)?)),
    }
}

/// The blocks that write the node at `path`, each once: a file included again repeats them.
fn layers(p: &Project, path: &str) -> Vec<Layer> {
    let mut seen = HashSet::new();
    let mut all = p.built.layers(&p.merged, path);
    all.retain(|l| seen.insert((l.file.clone(), l.line)));
    all
}

/// Property `q` of a block, as its file writes it.
fn written(p: &Project, q: &Property) -> String {
    let o = q.origin.as_ref();
    let as_written = o.and_then(|o| p.as_written(&o.file, o.line, &q.name));
    as_written.unwrap_or_else(|| squash(&q.raw))
}

/// A property name without its vendor prefix: `st,syncpol-rising` is `syncpol-rising`.
fn short(name: &str) -> &str {
    name.split_once(',').map_or(name, |(_, n)| n)
}

fn file_name(f: &Path) -> String {
    f.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// A Markdown link with `text` to line `line` of `file`.
fn link(text: &str, file: &Path, line: Option<usize>) -> String {
    let line = line.map(|l| format!("#L{l}")).unwrap_or_default();
    format!("[{text}]({}{line})", uri(file).as_str())
}

/// `s` with the characters Markdown reads as markup escaped.
fn md(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\`*_[]<>#|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `s` percent-encoded except for the characters a URI path keeps.
fn encode(s: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"/-._~".contains(&b);
    (s.bytes())
        .map(|b| match keep(b) {
            true => (b as char).to_string(),
            false => format!("%{b:02X}"),
        })
        .collect()
}

/// The `file:` URI of `f`, also the target of a terminal link.
pub(crate) fn uri(f: &Path) -> lsp::Uri {
    let p = uri_path(&f.to_string_lossy(), std::path::MAIN_SEPARATOR);
    let u = format!("file://{}", encode(&p));
    u.parse().expect("a file URI parses")
}

/// The file a `file:` URI names, with its links resolved.
fn path(u: &lsp::Uri) -> Option<PathBuf> {
    (u.scheme()?.as_str() == "file").then_some(())?;
    let p = u.path().as_estr().decode().into_string().ok()?;
    let p = file_path(&p, std::path::MAIN_SEPARATOR);
    Some(real(Path::new(&p)))
}

/// The path of a file URI for the file `f` on a system with separator `sep`: a Windows path
/// `C:\a` is `/C:/a`.
fn uri_path(f: &str, sep: char) -> String {
    match sep {
        '\\' if f.as_bytes().get(1) == Some(&b':') => format!("/{}", f.replace('\\', "/")),
        _ => f.to_string(),
    }
}

/// The file the decoded path `p` of a file URI names on a system with separator `sep`: `/c:/a`
/// is `C:\a` on Windows.
fn file_path(p: &str, sep: char) -> String {
    match (sep, p.as_bytes()) {
        ('\\', [b'/', d, b':', ..]) if d.is_ascii_alphabetic() => {
            format!(
                "{}{}",
                p[1..2].to_ascii_uppercase(),
                p[2..].replace('/', "\\")
            )
        }
        _ => p.to_string(),
    }
}

/// Whether `d` names a `.dtb`, a kernel build's tree, rather than a Zephyr build directory.
fn dtb(d: &Path) -> bool {
    d.extension().is_some_and(|e| e == "dtb")
}

/// The tree a build writes last: a kernel build's `.dtb` itself, a Zephyr build's zephyr.dts.
fn tree(dir: &Path) -> PathBuf {
    match dtb(dir) {
        true => dir.into(),
        false => dir.join("zephyr/zephyr.dts"),
    }
}

/// `.dtb` file `d` of a kernel build, named by the build's directory and the board by the
/// `.dtb`, with the sources that its preprocessed source and dtc's `/include/` name; why it has
/// none, as one built by fdtoverlay; `None` when `d` is not a kernel build's `.dtb`.
fn kernel_candidate(d: &Path) -> Option<Result<Candidate, String>> {
    let d = real(d);
    let k = kernel::of(&d).filter(|_| kernel::is_blob(&d))?;
    let tmp = dtc::preprocessed(&d);
    let why = match dtc::base(&d, &k.dir) {
        Some(b) => Some(dtc::NoOrigins::Overlays(b)),
        None => (!tmp.is_file()).then(|| dtc::NoOrigins::Preprocessed(tmp.clone())),
    };
    if let Some(why) = why {
        let why = format!(
            "{}: {why}, so {NAME} serves none of its sources",
            d.display()
        );
        return Some(Err(why));
    }
    let text = fs::read_to_string(tmp).unwrap_or_default();
    let text = dtc::include(&text, &d, &k.dir, &k.source);
    let files = text.lines().filter_map(|l| Some(source::marker(l)?.1));
    let read = (files.filter(|f| !f.starts_with('<'))).map(|f| real(&k.dir.join(f)));
    Some(Ok(Candidate {
        name: file_name(&k.dir),
        board: d.file_stem()?.to_string_lossy().into_owned(),
        built: mtime(&d),
        read: read.collect(),
        dir: d,
    }))
}

/// Whether `f` is a devicetree source; the others are C.
fn devicetree(f: &Path) -> bool {
    let ext = f.extension().and_then(|e| e.to_str());
    matches!(ext, Some("dts" | "dtsi" | "dtso" | "overlay"))
}

fn real(f: &Path) -> PathBuf {
    dunce::canonicalize(f).unwrap_or_else(|_| f.to_path_buf())
}

fn mtime(f: &Path) -> Option<SystemTime> {
    fs::metadata(f).and_then(|m| m.modified()).ok()
}

/// The sources newer than the build, with their links resolved; for a kernel build, the files
/// its preprocessed source names that are newer than the `.dtb`.
fn stale(p: &Project) -> Vec<PathBuf> {
    if let Some(b) = p.build() {
        return build::stale(b).iter().map(|f| real(f)).collect();
    }
    let Some(built) = mtime(&p.dts) else {
        return Vec::new();
    };
    let files = p.built.files().into_iter();
    files.filter(|f| mtime(f) > Some(built)).map(real).collect()
}

/// The edit that turns `old` into `new`: the lines between those they start and end with alike.
fn change(old: &str, new: &str) -> lsp::TextEdit {
    let (a, b): (Vec<&str>, Vec<&str>) = (
        old.split_inclusive('\n').collect(),
        new.split_inclusive('\n').collect(),
    );
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[pre..], &b[pre..]);
    let suf = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let last = old.rsplit('\n').next().unwrap_or_default();
    let end = lsp::Position::new(old.matches('\n').count() as u32, utf16(last));
    // Line `i` of `old`, or its end past the last line.
    let at = |i: usize| match i < pre + a.len() {
        true => lsp::Position::new(i as u32, 0),
        false => end,
    };
    let range = lsp::Range::new(at(pre), at(pre + a.len() - suf));
    lsp::TextEdit::new(range, b[..b.len() - suf].concat())
}

/// The length of `s` in UTF-16 code units, as LSP positions count.
fn utf16(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::RecvTimeoutError;
    use lsp_server::RequestId;

    /// An editor on the other end of a server running on a thread.
    struct Editor {
        conn: Connection,
        id: i32,
        /// Notifications that came while waiting for a response.
        seen: Vec<Notification>,
    }

    impl Editor {
        /// Start a server with `folder` as the workspace and `build` as the one build, for an editor
        /// that can create files in a workspace edit when `create`.
        fn start(folder: &Path, build: &Path, create: bool) -> Self {
            let (server, conn) = Connection::memory();
            spawn(move || run(server).unwrap());
            let mut e = Editor {
                conn,
                id: 0,
                seen: Vec::new(),
            };
            let mut init = json!({
                "capabilities": {"workspace": {
                    "inlayHint": {"refreshSupport": true},
                    "workspaceEdit": {"documentChanges": true, "resourceOperations": ["create"]},
                }},
                "workspaceFolders": [{"uri": uri(folder), "name": "w"}],
                "initializationOptions": {NAME: {"builds": [build]}},
            });
            if !create {
                init["capabilities"]["workspace"]["workspaceEdit"] = Value::Null;
            }
            e.request("initialize", init);
            e.send("initialized", json!({}));
            e
        }

        fn send(&self, method: &str, params: Value) {
            let n = Notification::new(method.into(), params);
            self.conn.sender.send(n.into()).unwrap();
        }

        fn next(&self) -> Message {
            match self.conn.receiver.recv_timeout(Duration::from_secs(30)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => panic!("no message in 30 s"),
                Err(e) => panic!("{e}"),
            }
        }

        fn request(&mut self, method: &str, params: Value) -> Value {
            self.id += 1;
            let r = Request::new(RequestId::from(self.id), method.into(), params);
            self.conn.sender.send(r.into()).unwrap();
            loop {
                match self.next() {
                    Message::Response(r) if r.id == RequestId::from(self.id) => {
                        return r.response_result.unwrap();
                    }
                    Message::Notification(n) => self.seen.push(n),
                    _ => {}
                }
            }
        }

        /// The next diagnostics published for `f`.
        fn diagnostics(&mut self, f: &Path) -> Vec<lsp::Diagnostic> {
            let want = json!(uri(f));
            let mine = |n: &Notification| {
                n.method == "textDocument/publishDiagnostics" && n.params["uri"] == want
            };
            let n = match self.seen.iter().position(mine) {
                Some(i) => self.seen.remove(i),
                None => loop {
                    match self.next() {
                        Message::Notification(n) if mine(&n) => break n,
                        Message::Notification(n) => self.seen.push(n),
                        _ => {}
                    }
                },
            };
            serde_json::from_value(n.params["diagnostics"].clone()).unwrap()
        }

        fn open(&self, f: &Path) {
            let text = fs::read_to_string(f).unwrap();
            let doc =
                json!({"uri": uri(f), "languageId": "devicetree", "version": 1, "text": text});
            self.send("textDocument/didOpen", json!({"textDocument": doc}));
        }

        fn hover(&mut self, f: &Path, line: u32) -> String {
            self.hover_at(f, line, 1)
        }

        /// The hover on the first `needle` of 1-based `line` of `f`.
        fn hover_on(&mut self, f: &Path, line: u32, needle: &str) -> String {
            let text = fs::read_to_string(f).unwrap();
            let l = text.lines().nth(line as usize - 1).unwrap();
            let at = l.find(needle).unwrap_or_else(|| panic!("{needle} in {l}"));
            self.hover_at(f, line, utf16(&l[..at]))
        }

        fn hover_at(&mut self, f: &Path, line: u32, character: u32) -> String {
            let at = json!({"line": line - 1, "character": character});
            let at = json!({"textDocument": {"uri": uri(f)}, "position": at});
            let h = self.request("textDocument/hover", at);
            h["contents"]["value"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        }

        /// The inlay hints of `f`, as `line: label`.
        fn hints(&mut self, f: &Path) -> Vec<String> {
            let at = |line| json!({"line": line, "character": 0});
            let range = json!({"start": at(0), "end": at(9999)});
            let h = self.request(
                "textDocument/inlayHint",
                json!({"textDocument": {"uri": uri(f)}, "range": range}),
            );
            let line = |h: &Value| h["position"]["line"].as_u64().unwrap() + 1;
            let h = h.as_array().unwrap().iter();
            h.map(|h| format!("{}: {}", line(h), h["label"].as_str().unwrap()))
                .collect()
        }

        /// The code actions on 0-based `line` of `f`.
        fn actions(&mut self, f: &Path, line: u32) -> Vec<Value> {
            let at = json!({"line": line, "character": 0});
            let a = json!({
                "textDocument": {"uri": uri(f)},
                "range": {"start": at, "end": at},
                "context": {"diagnostics": []},
            });
            let a = self.request("textDocument/codeAction", a);
            a.as_array().unwrap().clone()
        }

        fn stop(mut self) {
            self.request("shutdown", Value::Null);
            self.send("exit", Value::Null);
        }
    }

    /// Set the modification time of `f` `secs` seconds from now.
    fn touch(f: &Path, secs: u64) {
        let file = fs::File::options().write(true).open(f).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(secs))
            .unwrap();
    }

    const BOARD: &str = "/dts-v1/;\n/ { #address-cells = <1>; #size-cells = <1>;\n\
                         \tuart0: serial@1000 {\n\t\tcompatible = \"vnd,uart\";\n\
                         \t\treg = <0x1000 0x100>;\n\t\tcurrent-speed = <115200>;\n\
                         \t\tstatus = \"disabled\";\n\t};\n};\n";
    const OVERLAY: &str = "/ {\n\tchosen {\n\t\tzephyr,console = &uart0;\n\t};\n};\n\n\
                           &uart0 {\n\tcurrent-speed = <9600>;\n};\n";

    /// An application source that the build compiled.
    const MAIN: &str = "#define CONSOLE DT_CHOSEN(zephyr_console)\n\
                        const struct device *d = DEVICE_DT_GET(DT_NODELABEL(uart0));\n\
                        int speed = DT_PROP(CONSOLE, current_speed);\n\
                        #define DT_DRV_COMPAT vnd_uart\n\
                        int a = DT_INST_REG_ADDR(0) + DT_REG_SIZE(DT_PATH(serial_1000));\n\
                        #define SPEED(node) DT_PROP(node, current_speed),\n\
                        int speeds[] = {DT_FOREACH_CHILD(DT_ROOT, SPEED)};\n\
                        #define BASE(n) DT_INST_REG_ADDR(n) + \\\n\
                        \tDT_INST_PROP(n, current_speed)\n\
                        int bases[] = {DT_INST_FOREACH_STATUS_OKAY(BASE)};\n\
                        int b = DT_REG_ADDR(DT_INST(0, DT_DRV_COMPAT));\n\
                        #undef DT_DRV_COMPAT\n\
                        #define DT_DRV_COMPAT vnd_other\n\
                        #define UART DT_NODELABEL(uart0) \\\n\
                        \t/* the console */\n\
                        #define SPEED_OF(node) DT_PROP(node, current_speed)\n\
                        int s = SPEED_OF(UART);\n\
                        int t = SPEED_OF(DT_ROOT);\n";

    /// The tree a build of BOARD and OVERLAY merges, with uart0 at `status`.
    fn merged(status: &str) -> String {
        format!(
            "/dts-v1/;\n\n/* node '/' defined in board.dts:2 */\n/ {{\n\
             \t#address-cells = < 0x1 >;  /* in board.dts:2 */\n\
             \t#size-cells = < 0x1 >;     /* in board.dts:2 */\n\n\
             \t/* node '/serial@1000' defined in board.dts:3 */\n\tuart0: serial@1000 {{\n\
             \t\tcompatible = \"vnd,uart\";     /* in board.dts:4 */\n\
             \t\treg = < 0x1000 0x100 >;      /* in board.dts:5 */\n\
             \t\tcurrent-speed = < 0x2580 >;  /* in app/app.overlay:8 */\n\
             \t\tstatus = \"{status}\";         /* in board.dts:7 */\n\t}};\n\n\
             \t/* node '/chosen' defined in app/app.overlay:2 */\n\tchosen {{\n\
             \t\tzephyr,console = &uart0;     /* in app/app.overlay:3 */\n\t}};\n}};\n"
        )
    }

    /// A west workspace with a board, an application overlay and a build of the two.
    fn workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{NAME}-lsp-{name}-{}", std::process::id()));
        fs::create_dir_all(dir.join(".west")).unwrap();
        // Resolved before the build records it, so its paths match the ones expected here (macOS: /var is a link).
        let dir = real(&dir);
        let (board, overlay) = (dir.join("board.dts"), dir.join("app/app.overlay"));
        fs::create_dir_all(dir.join("app")).unwrap();
        fs::create_dir_all(dir.join("build/zephyr")).unwrap();
        fs::write(&board, BOARD).unwrap();
        fs::write(&overlay, OVERLAY).unwrap();
        let (b, o) = (board.display(), overlay.display());
        let pre = format!("# 1 {board:?}\n{BOARD}# 1 {overlay:?}\n{OVERLAY}");
        fs::write(dir.join("build/zephyr/zephyr.dts.pre"), pre).unwrap();
        let deps = format!("empty_file.o: {b} \\\n {o}\n");
        fs::write(dir.join("build/zephyr/zephyr.dts.d"), deps).unwrap();
        let cache = format!(
            "ZEPHYR_BASE:PATH={}\nAPPLICATION_SOURCE_DIR:PATH={}\nCACHED_BOARD:STRING=demo\n",
            dir.join("zephyr").display(),
            dir.join("app").display()
        );
        fs::write(dir.join("build/CMakeCache.txt"), cache).unwrap();
        fs::write(dir.join("build/zephyr/zephyr.dts"), merged("disabled")).unwrap();
        fs::write(dir.join("app/main.c"), MAIN).unwrap();
        let db = json!([{"directory": dir.join("app"), "file": "main.c"}]);
        fs::write(dir.join("build/compile_commands.json"), db.to_string()).unwrap();
        let header = "/* Node dependency ordering\n * 1 /serial@1000\n */\n\
                      #define DT_N_NODELABEL_uart0 DT_N_S_serial_1000\n\
                      #define DT_CHOSEN_zephyr_console DT_N_S_serial_1000\n\
                      #define DT_N_INST_0_vnd_uart DT_N_S_serial_1000\n";
        let gen_h = dir.join("build/zephyr/include/generated/zephyr");
        fs::create_dir_all(&gen_h).unwrap();
        fs::write(gen_h.join("devicetree_generated.h"), header).unwrap();
        dir
    }

    #[test]
    fn windows_file_uris() {
        let p = uri_path(r"C:\zp\my app\a.dts", '\\');
        let u = format!("file://{}", encode(&p));
        assert_eq!(u, "file:///C%3A/zp/my%20app/a.dts");
        let u: lsp::Uri = u.parse().unwrap();
        let back = u.path().as_estr().decode().into_string().unwrap();
        assert_eq!(file_path(&back, '\\'), r"C:\zp\my app\a.dts");
        // VS Code sends the drive in lower case, its colon encoded.
        assert_eq!(file_path("/c:/zp/a.dts", '\\'), r"C:\zp\a.dts");
        assert_eq!(uri_path("/zp/a:b.dts", '/'), "/zp/a:b.dts");
        assert_eq!(file_path("/c:/zp", '/'), "/c:/zp");
    }

    /// A build that fails to load loads again once its zephyr.dts changes. A reference to a
    /// disabled node that no compiled code takes is noted on the overlay line, under the
    /// property; the hovers and hints show the node and the values, and so do the hovers on node
    /// macros in C; a source newer than the build gets an info line, and a rebuild that enables
    /// the node clears both.
    #[test]
    fn serves_a_build() {
        let dir = workspace("serve");
        let (board, overlay) = (dir.join("board.dts"), dir.join("app/app.overlay"));
        let tree = dir.join("build/zephyr/zephyr.dts");
        fs::write(&tree, [0xff]).unwrap();
        // Older than the rebuild below, which may share its 16 ms tick of the Windows file clock.
        let file = fs::File::options().write(true).open(&tree).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let mut e = Editor::start(&dir, &dir.join("build"), true);
        e.open(&overlay);
        loop {
            match e.next() {
                Message::Notification(n) if n.method == "window/logMessage" => break,
                Message::Notification(n) => e.seen.push(n),
                _ => {}
            }
        }
        fs::write(&tree, merged("disabled")).unwrap();
        let found = e.diagnostics(&overlay);
        assert_eq!(found.len(), 1, "{found:#?}");
        let d = &found[0];
        assert_eq!(d.severity, Some(lsp::DiagnosticSeverity::INFORMATION));
        let range = lsp::Range::new(lsp::Position::new(2, 2), lsp::Position::new(2, 16));
        assert_eq!(d.range, range);
        assert!(
            d.message
                .starts_with("chosen zephyr,console points to disabled uart0\n")
        );
        let b = e.diagnostics(&board);
        assert!(b.is_empty(), "{b:?}");

        let node = e.hover(&overlay, 7);
        assert!(node.starts_with("/serial@1000&nbsp;&nbsp;&uart0  \n○ disabled · vnd,uart"));
        assert!(
            node.contains("Written by  \n&nbsp;&nbsp;[board.dts:3]("),
            "{node}"
        );
        assert!(node.contains("[this file:7]("), "{node}");
        assert!(node.ends_with("&nbsp;&nbsp;build build"), "{node}");
        let prop = e.hover(&overlay, 8);
        assert!(prop.starts_with("current-speed = \\<9600\\>&nbsp;&nbsp;&nbsp;(final)  \n"));
        assert!(
            prop.contains("\\<115200\\>&nbsp;&nbsp;[board.dts:6]("),
            "{prop}"
        );
        assert!(prop.ends_with("&nbsp;&nbsp;&nbsp;wins"), "{prop}");
        assert_eq!(e.hover(&overlay, 6), "");

        let main = dir.join("app/main.c");
        e.open(&main);
        let label = e.hover_on(&main, 2, "uart0");
        assert!(
            label.starts_with("/serial@1000&nbsp;&nbsp;&uart0  \n"),
            "{label}"
        );
        assert!(label.contains("[app.overlay:7]("), "{label}");
        assert!(
            label.contains(&format!("{}#L7", uri(&overlay).as_str())),
            "{label}"
        );
        assert!(label.contains("%22line%22%3A7"), "{label}");
        assert_eq!(e.hover_on(&main, 2, "DEVICE_DT_GET"), label);
        assert_eq!(e.hover_on(&main, 1, "CONSOLE"), label);
        let speed = e.hover_on(&main, 3, "DT_PROP");
        assert!(speed.starts_with("current-speed = \\<9600\\>"), "{speed}");
        assert_eq!(e.hover_on(&main, 3, "current_speed"), speed);
        assert_eq!(e.hover_on(&main, 2, "device"), "");
        let reg = e.hover_on(&main, 5, "DT_INST_REG_ADDR");
        assert!(reg.starts_with("reg = \\<0x1000 0x100\\>"), "{reg}");
        assert_eq!(e.hover_on(&main, 5, "DT_REG_SIZE"), reg);
        assert_eq!(e.hover_on(&main, 5, "DT_PATH"), label);
        assert_eq!(e.hover_on(&main, 11, "DT_REG_ADDR"), reg);
        assert_eq!(e.hover_on(&main, 17, "UART"), label);
        let calls = e.hover_on(&main, 16, "node");
        assert!(
            calls.contains("[line 17](") && calls.contains("[line 18]("),
            "{calls}"
        );
        let at = |f: &Path, l: usize| format!("{}#L{l}", uri(f).as_str());
        let speeds = format!(
            "current-speed, for each child of /&nbsp;&nbsp;&nbsp;(DT\\_FOREACH\\_CHILD, [line 7]({}))  \n\
             &nbsp;&nbsp;serial@1000&nbsp;&nbsp;&uart0&nbsp;&nbsp;\\<9600\\>&nbsp;&nbsp;[app.overlay:8]({})  \n\
             &nbsp;&nbsp;chosen&nbsp;&nbsp;not set",
            at(&main, 7),
            at(&overlay, 8)
        );
        assert_eq!(e.hover_on(&main, 6, "DT_PROP"), speeds);
        assert_eq!(e.hover_on(&main, 9, "DT_INST_PROP"), "");
        let children = e.hover_on(&main, 6, "node");
        assert!(children.starts_with("Each child of /"), "{children}");
        assert_eq!(e.hover_on(&main, 6, "SPEED"), children);
        assert_eq!(e.hints(&main), Vec::<String>::new());
        assert_eq!(
            e.hints(&overlay),
            ["2: ● okay", "7: ○ disabled", "8: was <115200>, board.dts:6"]
        );
        assert_eq!(
            e.hints(&board),
            ["3: ○ disabled", "6: overridden in app.overlay:8"]
        );

        e.seen.clear();
        touch(&overlay, 60);
        let found = e.diagnostics(&overlay);
        assert_eq!(found.len(), 2);
        assert!(
            found[1]
                .message
                .starts_with("The build is older than this file.")
        );

        let tree = dir.join("build/zephyr/zephyr.dts");
        fs::write(&tree, merged("okay")).unwrap();
        touch(&tree, 120);
        // The touched overlay made the server read the old build again, and it may still be
        // publishing that: the new tree has no problem left.
        let found = loop {
            let found = e.diagnostics(&overlay);
            if found.is_empty() {
                break found;
            }
        };
        let bases = e.hover_on(&main, 9, "DT_INST_PROP");
        let each = format!(
            "for each okay instance of vnd,uart&nbsp;&nbsp;&nbsp;\
             (DT\\_INST\\_FOREACH\\_STATUS\\_OKAY, [line 10]({}))",
            at(&main, 10)
        );
        assert!(
            bases.starts_with(&format!("current-speed, {each}  \n")),
            "{bases}"
        );
        assert!(
            e.hover_on(&main, 8, "DT_INST_REG")
                .starts_with("reg, for each okay")
        );
        let uart = format!(
            "serial@1000&nbsp;&nbsp;&uart0&nbsp;&nbsp;[app.overlay:7]({})",
            at(&overlay, 7)
        );
        assert_eq!(
            e.hover_on(&main, 8, "n)"),
            format!("Each {}  \n&nbsp;&nbsp;{uart}", &each[9..])
        );
        e.stop();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, []);
    }

    /// A property that the last overlay deletes is deleted in the end, not given a value.
    #[test]
    fn deleted_last() {
        let dir = workspace("deleted");
        let (board, overlay) = (dir.join("board.dts"), dir.join("app/app.overlay"));
        let text = "&uart0 {\n\t/delete-property/ current-speed;\n};\n";
        fs::write(&overlay, text).unwrap();
        let pre = format!("# 1 {board:?}\n{BOARD}# 1 {overlay:?}\n{text}");
        fs::write(dir.join("build/zephyr/zephyr.dts.pre"), pre).unwrap();
        let p = Project::open(&dir.join("build"), None, &config::Zephyr::default()).unwrap();
        let n = p.merged.find_path("/serial@1000").unwrap();
        let hover = prop_hover(&p, n, "current-speed", &board);
        fs::remove_dir_all(&dir).unwrap();
        assert!(hover.starts_with("current-speed deleted&nbsp;"), "{hover}");
        assert!(
            hover.contains("deleted&nbsp;&nbsp;[app.overlay:1]("),
            "{hover}"
        );
    }

    /// A tick while the build loads again publishes nothing, even when the sources stopped being
    /// newer than the build: the old tree would be shown as if it were the new one, and the load
    /// publishes the new tree once it is done.
    #[test]
    fn waits_for_the_load() {
        let dir = workspace("wait");
        let build = dir.join("build");
        let (out, sent) = unbounded();
        let mut s = Server {
            out,
            done: unbounded().0,
            cfg: config::Zephyr::default(),
            folders: vec![dir.clone()],
            builds: Some(vec![build.clone()]),
            told: false,
            hints: true,
            init: None,
            candidates: Vec::new(),
            slots: HashMap::new(),
            docs: HashMap::new(),
            last: None,
            chosen: None,
            asked: 0,
            hint_refresh: false,
            create: false,
        };
        s.find();
        let slot = Slot {
            p: Some(Project::open(&build, None, &s.cfg).unwrap()),
            loading: true,
            stale: vec![dir.join("app/app.overlay")],
            ..Slot::default()
        };
        s.slots.insert(build, slot);
        s.tick();
        drop(s);
        fs::remove_dir_all(&dir).unwrap();
        let sent: Vec<Message> = sent.try_iter().collect();
        assert!(sent.is_empty(), "{sent:?}");
    }

    /// The quick fixes write what `f` writes: an enable into the overlay's block for the node, or
    /// into a new block when the editor's text has none, a rename in place, and the whole text of
    /// a new overlay when the build has none and the editor can create it. Each edits only the
    /// lines it changes, and two problems with one fix share it. A line without an exact fix gets
    /// none, and so do a fix already written and an overlay outside the application.
    #[test]
    fn quick_fixes() {
        let dir = workspace("fix");
        let (board, overlay) = (dir.join("board.dts"), dir.join("app/app.overlay"));
        let typo = OVERLAY
            .replace("current-speed", "current_speed")
            .replace("&uart0;\n", "&uart0; zephyr,shell-uart = &uart0;\n");
        fs::write(&overlay, &typo).unwrap();
        let pre = format!("# 1 {board:?}\n{BOARD}# 1 {overlay:?}\n{typo}");
        fs::write(dir.join("build/zephyr/zephyr.dts.pre"), pre).unwrap();
        let tree = (merged("disabled").replace(
            "\t\tcurrent-speed = < 0x2580 >;  /* in app/app.overlay:8 */\n",
            "\t\tcurrent-speed = < 0x1c200 >;  /* in board.dts:6 */\n\
             \t\tcurrent_speed = < 0x2580 >;  /* in app/app.overlay:8 */\n",
        ))
        .replace(
            "\t};\n};\n",
            "\t\tzephyr,shell-uart = &uart0;   /* in app/app.overlay:3 */\n\t};\n};\n",
        );
        fs::write(dir.join("build/zephyr/zephyr.dts"), tree).unwrap();
        let bindings = dir.join("zephyr/dts/bindings");
        fs::create_dir_all(&bindings).unwrap();
        let yaml = "compatible: \"vnd,uart\"\nproperties:\n  reg:\n    type: array\n\
                    \x20 current-speed:\n    type: int\n";
        fs::write(bindings.join("vnd,uart.yaml"), yaml).unwrap();
        let cache = dir.join("build/CMakeCache.txt");
        let plain = fs::read_to_string(&cache).unwrap();
        let session = |overlay_file: &str, create: bool| {
            let line = format!("DTC_OVERLAY_FILE:STRING={overlay_file}\n");
            fs::write(&cache, plain.clone() + &line).unwrap();
            let mut e = Editor::start(&dir, &dir.join("build"), create);
            e.open(&overlay);
            e.diagnostics(&overlay);
            e
        };
        let titles = |a: &[Value]| -> Vec<String> {
            a.iter()
                .map(|a| a["title"].as_str().unwrap().into())
                .collect()
        };
        let changed = |a: &Value| a["edit"]["changes"][uri(&overlay).as_str()].clone();
        // An edit that puts `text` in place of 0-based lines `from` to `to`, `to` not included.
        let lines = |from: u32, to: u32, text: &str| {
            let at = |line| json!({"line": line, "character": 0});
            json!([{"range": {"start": at(from), "end": at(to)}, "newText": text}])
        };
        let block = "&uart0 {\n\tstatus = \"okay\";\n};\n";

        let mut e = session("app.overlay", true);
        let enable = e.actions(&overlay, 2);
        assert_eq!(titles(&enable), ["Enable uart0 in app.overlay"]);
        assert_eq!(enable[0]["kind"], "quickfix");
        let d = enable[0]["diagnostics"].as_array().unwrap();
        let d: Vec<&str> = d.iter().map(|d| d["message"].as_str().unwrap()).collect();
        assert!(
            d[0].starts_with("chosen zephyr,console points to disabled uart0")
                && d[1].starts_with("chosen zephyr,shell-uart points to disabled uart0"),
            "{d:?}"
        );
        let okay = "\tstatus = \"okay\";\n";
        assert_eq!(changed(&enable[0]), lines(8, 8, okay));
        let rename = e.actions(&overlay, 7);
        let title = "Rename current_speed to current-speed in app.overlay";
        assert_eq!(titles(&rename), [title]);
        assert_eq!(
            changed(&rename[0]),
            lines(7, 8, "\tcurrent-speed = <9600>;\n")
        );
        assert_eq!(e.actions(&overlay, 0), Vec::<Value>::new());
        // The editor's text is the one edited: once it has the fix, there is none to offer, and
        // without a block for uart0 the fix adds one.
        let edited = |e: &Editor, text: &str| {
            let text = json!([{"text": text}]);
            let doc = json!({"uri": uri(&overlay), "version": 2});
            e.send(
                "textDocument/didChange",
                json!({"textDocument": doc, "contentChanges": text}),
            );
        };
        edited(&e, &typo.replace("<9600>;\n", &format!("<9600>;\n{okay}")));
        assert_eq!(e.actions(&overlay, 2), Vec::<Value>::new());
        let chosen = &typo[..typo.find("\n&uart0").unwrap()];
        edited(&e, chosen);
        let added = e.actions(&overlay, 2);
        assert_eq!(changed(&added[0]), lines(5, 5, &format!("\n{block}")));
        e.stop();

        let new = dir.join("app/boards/demo.overlay");
        let mut e = session("", false);
        assert_eq!(e.actions(&overlay, 2), Vec::<Value>::new());
        e.stop();
        let mut e = session("", true);
        let create = e.actions(&overlay, 2);
        let title = "Enable uart0 in demo.overlay, a new overlay: configure the build again";
        assert_eq!(titles(&create), [title]);
        let at = json!({"line": 0, "character": 0});
        let changes = json!([
            {"kind": "create", "uri": uri(&new)},
            {
                "textDocument": {"uri": uri(&new), "version": null},
                "edits": [{"range": {"start": at, "end": at}, "newText": block}],
            },
        ]);
        assert_eq!(create[0]["edit"]["documentChanges"], changes);
        e.stop();

        let outside = dir.join("outside.overlay");
        fs::write(&outside, "").unwrap();
        let mut e = session(&outside.display().to_string(), true);
        let none = e.actions(&overlay, 2);
        e.stop();
        let made = new.exists();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(none, Vec::<Value>::new());
        assert!(!made, "the server wrote {}", new.display());
    }

    /// An edit spans the lines that differ, up to the end of a last line without a newline,
    /// counted in UTF-16.
    #[test]
    fn changed_lines() {
        let range = |a: (u32, u32), b: (u32, u32)| {
            let at = |(l, c)| lsp::Position::new(l, c);
            lsp::Range::new(at(a), at(b))
        };
        let e = change("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n");
        assert_eq!(
            (e.range, e.new_text.as_str()),
            (range((1, 0), (2, 0)), "B\r\n")
        );
        let e = change("/ {};\n\u{e9}\u{1f600}", "/ {};\n\u{e9}\u{1f600}\n\nx\n");
        let want = (range((1, 0), (1, 3)), "\u{e9}\u{1f600}\n\nx\n");
        assert_eq!((e.range, e.new_text.as_str()), want);
    }

    /// A copy of `build` at `to`, so that a rebuild can be faked by touching it.
    fn copy(build: &Path, to: PathBuf) -> PathBuf {
        for e in walkdir::WalkDir::new(build).follow_links(true) {
            let e = e.unwrap();
            let at = to.join(e.path().strip_prefix(build).unwrap());
            match e.file_type().is_dir() {
                true => fs::create_dir_all(&at).unwrap(),
                false => _ = fs::copy(e.path(), &at).unwrap(),
            }
        }
        to
    }

    /// `dtective.useBuild` moves the overlay to an older build named by a path that is not
    /// canonical. A reload of the build it left keeps the other build's diagnostics, and once the
    /// other build is deleted, the first serves the overlay again.
    #[test]
    fn switches_builds() {
        let dir = workspace("switch");
        let overlay = dir.join("app/app.overlay");
        let old = copy(&dir.join("build"), dir.join("build-old"));
        fs::write(old.join("zephyr/zephyr.dts"), merged("okay")).unwrap();
        let tree = dir.join("build/zephyr/zephyr.dts");
        touch(&tree, 60);
        let mut e = Editor::start(&dir, &dir.join("build"), true);
        e.open(&overlay);
        assert_eq!(e.diagnostics(&overlay).len(), 1);
        let other = dir.join("app/../build-old");
        let builds = json!({NAME: {"builds": [dir.join("build"), &other]}});
        e.send(
            "workspace/didChangeConfiguration",
            json!({"settings": builds}),
        );
        assert_eq!(e.diagnostics(&overlay).len(), 1);
        let us = json!({"command": "dtective.useBuild", "arguments": [&other]});
        e.request("workspace/executeCommand", us);
        assert_eq!(e.diagnostics(&overlay), []);

        // Every message of the old build's publish has come before this answer.
        e.hover(&overlay, 1);
        e.seen.clear();
        touch(&tree, 120);
        // Its inlay hint refresh ends the publish of the reloaded build.
        while let Message::Notification(n) = e.next() {
            e.seen.push(n);
        }
        let mine = json!(uri(&overlay));
        let wiped = (e.seen.iter()).any(|n| n.params["uri"] == mine);

        fs::remove_dir_all(&old).unwrap();
        while e.diagnostics(&overlay).len() != 1 {}
        e.stop();
        fs::remove_dir_all(&dir).unwrap();
        assert!(!wiped);
    }

    /// In the tsc build, the overlay, the board's `.dts` and the SoC's `.dtsi` each get what the
    /// mockup shows, and a rebuild publishes the problems again.
    #[test]
    fn serves_the_tsc_build() {
        let Some(ws) = dtective::workspace() else {
            return;
        };
        let build = ws.join(dtective::build_dir("tsc"));
        if !build.join("zephyr/zephyr.dts").is_file() {
            return;
        }
        let build = copy(
            &build,
            std::env::temp_dir().join(format!("{NAME}-lsp-copy-{}", std::process::id())),
        );
        let z = ws.join("zephyr");
        let overlay = z.join("tests/drivers/input/tsc_keys/boards/stm32u083c_dk.overlay");
        let board = z.join("boards/st/stm32u083c_dk/stm32u083c_dk.dts");
        let soc = z.join("dts/arm/st/u0/stm32u0.dtsi");
        let mut e = Editor::start(&z, &build, true);
        for f in [&overlay, &board, &soc] {
            e.open(f);
        }
        let found = e.diagnostics(&board);
        let conflict = found
            .iter()
            .find(|d| d.message.starts_with("PA5 is also pwm2's pin"));
        let conflict = conflict.unwrap_or_else(|| panic!("{found:?}"));
        assert_eq!(
            (conflict.range.start.line, conflict.range.start.character),
            (36, 3)
        );
        assert_eq!(conflict.range.end.character, 8);
        assert!(
            conflict.message.contains("in pinctrl-0 at line 157"),
            "{}",
            conflict.message
        );
        let tsc = e.hover(&overlay, 15);
        let driver = "Driver&nbsp;&nbsp;[input\\_tsc\\_keys.c:24](";
        assert!(
            tsc.starts_with("/soc/tsc@40024000&nbsp;&nbsp;&tsc  \n● okay · st,stm32-tsc · input")
        );
        assert!(tsc.contains(driver), "{tsc}");
        assert!(tsc.contains("), built (INPUT_STM32_TSC_KEYS=y)"), "{tsc}");
        assert!(tsc.contains("compatible, reg, clocks, …, status"), "{tsc}");
        assert!(
            tsc.contains("synced-acquisition, syncpol-rising, 4 changed"),
            "{tsc}"
        );
        assert!(
            tsc.contains("Used by&nbsp;&nbsp;[test\\_stm32\\_tsc.c]("),
            "{tsc}"
        );
        assert!(!tsc.contains("devicetree\\_generated"), "{tsc}");
        let prop = e.hover(&overlay, 21);
        assert!(
            prop.ends_with("Binding: required, int, st,stm32-tsc.yaml"),
            "{prop}"
        );
        assert!(
            e.hover(&soc, 645)
                .starts_with("compatible = \"st,stm32-tsc\"")
        );
        let hints = e.hints(&overlay);
        for h in [
            "15: ● okay · input_tsc_keys.c · INPUT_STM32_TSC_KEYS=y",
            "17: was 4 pins, stm32u083c_dk.dts:170",
            "21: was <2>, stm32u083c_dk.dts:173",
            "31: already okay in stm32u083c_dk.dts:180",
        ] {
            assert!(hints.contains(&h.to_string()), "{h} in {hints:?}");
        }
        assert!(
            e.hints(&board)
                .contains(&"173: overridden in stm32u083c_dk.overlay:21".into())
        );

        let c = z.join("tests/drivers/input/tsc_keys/src/test_stm32_tsc.c");
        e.open(&c);
        let node = e.hover_on(&c, 39, "TSC_NODE");
        assert!(
            node.starts_with("/soc/tsc@40024000&nbsp;&nbsp;&tsc  \n● okay"),
            "{node}"
        );
        assert!(node.contains("[stm32u083c_dk.overlay:15]("), "{node}");
        assert_eq!(e.hover_on(&c, 50, "DEVICE_DT_GET"), node);
        assert_eq!(e.hover_on(&c, 50, "TSC_NODE"), node);
        let reg = e.hover_on(&c, 57, "DT_REG_ADDR");
        assert!(reg.starts_with("reg = "), "{reg}");
        let pgpsc = e.hover_on(&c, 60, "st_pulse");
        assert!(
            pgpsc.starts_with("st,pulse-generator-prescaler = "),
            "{pgpsc}"
        );
        assert!(pgpsc.contains("[stm32u083c_dk.overlay:"), "{pgpsc}");
        assert_eq!(e.hover_on(&c, 60, "DT_PROP"), pgpsc);
        assert!(
            e.hover_on(&c, 46, "GPIO_DT_SPEC_GET")
                .starts_with("signal-gpios = ")
        );
        assert_eq!(e.hover_on(&c, 60, "LOG2CEIL"), "");
        assert_eq!(e.hover_on(&c, 57, "TSC_TypeDef"), "");
        let row = |f: &str, l: usize| {
            let b = z.join("boards/st/stm32u083c_dk/stm32u083c_dk.dts");
            format!(
                "{f}&nbsp;&nbsp;[stm32u083c_dk.dts:{l}]({}#L{l})",
                uri(&b).as_str()
            )
        };
        let g1 = "  \n&nbsp;&nbsp;g1&nbsp;&nbsp;&tsc\\_group1&nbsp;&nbsp;";
        let g6 = "  \n&nbsp;&nbsp;g6&nbsp;&nbsp;&tsc\\_group6&nbsp;&nbsp;";
        let each = format!(
            "for each okay child of /soc/tsc@40024000&nbsp;&nbsp;&nbsp;\
             (DT\\_FOREACH\\_CHILD\\_STATUS\\_OKAY, [line 182]({}#L182))",
            uri(&c).as_str()
        );
        let group = e.hover_on(&c, 147, "DT_PROP");
        let want = format!(
            "group, {each}{g1}{}{g6}{}",
            row("\\<1\\>", 183),
            row("\\<6\\>", 190)
        );
        assert_eq!(group, want + "  \nBinding: required, int");
        assert_eq!(e.hover_on(&c, 147, "group)"), group);
        let ios = row("\\<TSC\\_IO2\\> = 2", 184);
        assert!(
            e.hover_on(&c, 148, "DT_PROP")
                .starts_with(&format!("channel-ios, {each}{g1}{ios}")),
        );
        let shield = format!(
            "st,use-as-shield, {each}{g1}{}{g6}not set",
            row("true", 186)
        );
        assert!(e.hover_on(&c, 150, "DT_PROP").starts_with(&shield));
        let nodes = format!("Each{}{g1}{}{g6}{}", &each[8..], row("", 182), row("", 189));
        let nodes = nodes.replace("&nbsp;&nbsp;&nbsp;&nbsp;[", "&nbsp;&nbsp;[");
        assert_eq!(e.hover_on(&c, 145, "node"), nodes);
        assert_eq!(e.hover_on(&c, 147, "node"), nodes);
        assert_eq!(e.hover_on(&c, 180, "node"), nodes);
        assert_eq!(e.hover_on(&c, 143, "val"), "");

        e.seen.clear();
        touch(&build.join("zephyr/zephyr.dts"), 60);
        let again = e.diagnostics(&board);
        e.stop();
        fs::remove_dir_all(&build).unwrap();
        assert_eq!(again, found);
    }

    /// The SoC file of the kernel build below: a header's macro in a value, a node the board
    /// deletes, an AMBA device no driver's id table names and a node with fallback compatibles.
    const SOC: &str = "// SPDX-License-Identifier: Apache-2.0\n\
                       #include <dt-bindings/acme.h>\n\n\
                       / {\n\t#address-cells = <1>;\n\t#size-cells = <1>;\n\n\
                       \tuart0: serial@1000 {\n\t\tcompatible = \"acme,uart\";\n\
                       \t\treg = <0x1000 0x100>;\n\t\tclocks = <&clk ACME_CLK_UART>;\n\
                       \t\tstatus = \"disabled\";\n\t};\n\n\
                       \tclk: clock-controller@5000 {\n\t\tcompatible = \"acme,clk\";\n\
                       \t\treg = <0x5000 0x100>;\n\t\t#clock-cells = <1>;\n\t};\n\n\
                       \ttrace: trace@4000 {\n\t\tcompatible = \"acme,trace\", \"arm,primecell\";\n\
                       \t\treg = <0x4000 0x1000>;\n\t};\n\n\
                       \tmmc@2000 {\n\t\tcompatible = \"acme,mmc\", \"arm,primecell\";\n\
                       \t\tarm,primecell-periphid = <0x01341181>;\n\
                       \t\treg = <0x2000 0x1000>;\n\t};\n\n\
                       \tserial@9000 {\n\t\tcompatible = \"arm,pl011\", \"arm,primecell\";\n\
                       \t\treg = <0x9000 0x1000>;\n\t};\n\n\
                       \tdma@8000 {\n\
                       \t\tcompatible = \"acme,dma-v2\", \"acme,dma\", \"acme,uart-v1\";\n\
                       \t\treg = <0x8000 0x100>;\n\t};\n};\n";
    /// The board file: a property written through a macro, a deleted node, a node dtc warns
    /// about and registers that overlap the uart's.
    const KBOARD: &str = "// SPDX-License-Identifier: Apache-2.0\n/dts-v1/;\n\n\
                          #include \"acme.dtsi\"\n\n\
                          #define UART_OKAY status = \"okay\"\n\n\
                          &uart0 {\n\tcurrent-speed = <ACME_BAUD>;\n\tUART_OKAY;\n};\n\n\
                          /delete-node/ &trace;\n\n\
                          / {\n\tleds@0 {\n\t\tcompatible = \"gpio-leds\";\n\t};\n};\n\n\
                          &clk {\n\treg = <0x1080 0x100>;\n};\n";

    /// The kernel build of the used-by fixture with KBOARD as acme.dts, which includes SOC, and
    /// the preprocessed source Kbuild leaves beside acme.dtb, as cpp writes it; `None` without
    /// dtc, which reads it.
    fn kernel_build(name: &str) -> Option<PathBuf> {
        if std::process::Command::new("dtc")
            .arg("-v")
            .output()
            .is_err()
        {
            eprintln!("no dtc");
            return None;
        }
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/used-by");
        let dir = std::env::temp_dir().join(format!("{NAME}-lsp-{name}-{}", std::process::id()));
        let dir = real(&copy(&fixture, dir));
        let dts = dir.join("src/arch/arm/boot/dts");
        let (board, soc, h) = (
            dts.join("acme.dts"),
            dts.join("acme.dtsi"),
            dir.join("src/include/dt-bindings/acme.h"),
        );
        fs::create_dir_all(h.parent().unwrap()).unwrap();
        fs::write(&h, "#define ACME_CLK_UART 3\n#define ACME_BAUD 115200\n").unwrap();
        fs::write(&board, KBOARD).unwrap();
        fs::write(&soc, SOC).unwrap();
        let soc_pre = SOC
            .replace(
                "#include <dt-bindings/acme.h>",
                &format!("# 1 {h:?} 1\n# 3 {soc:?} 2"),
            )
            .replace("ACME_CLK_UART", "3");
        let board_pre = KBOARD
            .replace(
                "#include \"acme.dtsi\"\n",
                &format!("# 1 {soc:?} 1\n{soc_pre}# 5 {board:?} 2\n"),
            )
            .replace("#define UART_OKAY status = \"okay\"", "")
            .replace("UART_OKAY", "status = \"okay\"")
            .replace("ACME_BAUD", "115200");
        let pre = format!(
            "# 0 {board:?}\n# 0 \"<built-in>\"\n# 0 \"<command-line>\"\n# 1 {board:?}\n{board_pre}"
        );
        let dtb = dir.join("build/arch/arm/boot/dts/acme.dtb");
        fs::write(dtc::preprocessed(&dtb), pre).unwrap();
        Some(dir)
    }

    /// A kernel build's `.dtb` serves the files its preprocessed source names: dtc's warning and
    /// a kernel check's on the board lines, hovers and hints through the header's macros and the board's, with the
    /// driver and module the build compiled; nothing on a macro's definition or on a node the
    /// board deletes, and no quick fix. A source newer than the `.dtb` gets an info line. A
    /// `.dtsi` that is not one of its sources gets nothing, and the editor is told once which
    /// `.dtb` is served.
    #[test]
    fn serves_a_kernel_build() {
        let Some(dir) = kernel_build("kernel") else {
            return;
        };
        let dts = dir.join("src/arch/arm/boot/dts");
        let (board, soc) = (dts.join("acme.dts"), dts.join("acme.dtsi"));
        let dtb = dir.join("build/arch/arm/boot/dts/acme.dtb");
        touch(&dtb, 1);
        let mut e = Editor::start(&dir.join("src"), &dtb, true);
        e.open(&board);
        e.open(&soc);
        let found = e.diagnostics(&board);
        assert_eq!(found.len(), 2, "{found:#?}");
        let range = lsp::Range::new(lsp::Position::new(15, 1), lsp::Position::new(15, 9));
        assert_eq!(found[0].range, range);
        assert_eq!(found[0].severity, Some(lsp::DiagnosticSeverity::WARNING));
        assert!(
            found[0]
                .message
                .starts_with("unit_address_vs_reg: node has a unit name"),
            "{}",
            found[0].message
        );
        assert!(
            found[0].message.ends_with(", in line 16."),
            "{}",
            found[0].message
        );
        // A kernel check: the registers the board gives clk.
        assert_eq!(found[1].range.start.line, 21);
        assert!(
            found[1]
                .message
                .starts_with("clk overlaps uart0 at 0x1080\n"),
            "{}",
            found[1].message
        );
        assert_eq!(e.diagnostics(&soc), []);

        let at = |f: &Path, l: usize| format!("{}#L{l}", uri(f).as_str());
        let uart = e.hover(&board, 8);
        assert!(uart.starts_with("/serial@1000&nbsp;&nbsp;&uart0  \n● okay · acme,uart\n\n"));
        let module = dir.join("src/drivers/tty/acme-uart.c");
        let driver = format!(
            "Driver&nbsp;&nbsp;[acme-uart.c:6]({}), built (ACME_UART=m)",
            at(&module, 6)
        );
        assert!(uart.contains(&driver), "{uart}");
        let written = format!(
            "&nbsp;&nbsp;[acme.dtsi:8]({})&nbsp;&nbsp;compatible, reg, clocks, status  \n\
             &nbsp;&nbsp;[this file:8]({})&nbsp;&nbsp;current-speed&nbsp;&nbsp;status → \"okay\"  \n",
            at(&soc, 8),
            at(&board, 8)
        );
        assert!(uart.contains(&written), "{uart}");
        assert!(uart.contains(&encode(&json!(dtb).to_string())), "{uart}");
        assert!(uart.ends_with("&nbsp;&nbsp;build build"), "{uart}");
        assert!(e.hover(&soc, 8).contains(&driver));
        // The values as the files write them, macros and all; the status the board writes
        // through its own macro.
        let speed = e.hover(&board, 9);
        assert!(
            speed.starts_with("current-speed = \\<ACME\\_BAUD\\>&nbsp;"),
            "{speed}"
        );
        let status = format!(
            "status = \"okay\"&nbsp;&nbsp;&nbsp;(final)  \n\
             &nbsp;&nbsp;\"disabled\"&nbsp;&nbsp;[acme.dtsi:12]({})  \n\
             &nbsp;&nbsp;\"okay\"&nbsp;&nbsp;[this file:10]({})&nbsp;&nbsp;&nbsp;wins",
            at(&soc, 12),
            at(&board, 10)
        );
        assert_eq!(e.hover(&board, 10), status);
        assert!(
            e.hover(&soc, 11)
                .starts_with("clocks = \\<&clk ACME\\_CLK\\_UART\\>")
        );
        assert_eq!(e.hover(&board, 6), "");
        assert_eq!(e.hover(&soc, 22), "");
        let clk = e.hover(&soc, 15);
        let irq = dir.join("src/drivers/irq/acme-irq.c");
        let built = format!(
            "Driver&nbsp;&nbsp;[acme-irq.c:5]({}), built\n\n",
            at(&irq, 5)
        );
        assert!(clk.contains(&built), "{clk}");
        assert_eq!(
            e.hints(&board),
            [
                "8: ● okay · acme-uart.c · ACME_UART=m",
                "10: was disabled, acme.dtsi:12",
                "16: ● okay · no driver built",
                "21: ● okay · acme-irq.c",
                "22: was <0x5000 0x100>, acme.dtsi:17"
            ]
        );
        assert_eq!(
            e.hints(&soc),
            [
                "8: ● okay · acme-uart.c · ACME_UART=m",
                "12: overridden in acme.dts:10",
                "15: ● okay · acme-irq.c",
                "17: overridden in acme.dts:22",
                "26: ● okay · mmc-core.c · ACME_MMC=y",
                "32: ● okay",
                "37: ● okay · dma-core.c · ACME_DMA=y"
            ]
        );
        // The code that names a compatible uses the node; fallback drivers do not.
        let dma = e.hover(&soc, 37);
        let used = format!(
            "\n\nUsed by&nbsp;&nbsp;[acme-uart.c:12]({})  \n",
            at(&module, 12)
        );
        assert!(dma.contains(&used), "{dma}");
        assert_eq!(e.actions(&board, 15), Vec::<Value>::new());

        let (other, more) = (dts.join("other.dtsi"), dts.join("more.dtsi"));
        for f in [&other, &more] {
            fs::write(f, "/ {\n};\n").unwrap();
            e.open(f);
        }
        assert_eq!(e.hover(&other, 1), "");
        let told: Vec<&Value> = (e.seen.iter())
            .filter(|n| n.method == "window/showMessage")
            .map(|n| &n.params)
            .collect();
        let message = "dtective serves the sources of acme.dtb; other.dtsi is not one of them.";
        assert_eq!(told, [&json!({"type": 3, "message": message})]);

        e.seen.clear();
        touch(&board, 60);
        let found = e.diagnostics(&board);
        assert_eq!(found.len(), 3);
        assert!(
            found[2]
                .message
                .starts_with("The build is older than this file.")
        );

        // A .dtb fdtoverlay built has no sources: the log says why, and no file is told about.
        let over = dtb.with_file_name("acme-over.dtb");
        fs::copy(&dtb, &over).unwrap();
        let cmd = "savedcmd_acme-over.dtb := ./scripts/dtc/fdtoverlay -o \
                   arch/arm/boot/dts/acme-over.dtb -i arch/arm/boot/dts/acme.dtb o.dtbo\n";
        fs::write(over.with_file_name(".acme-over.dtb.cmd"), cmd).unwrap();
        let builds = json!({NAME: {"builds": [&over]}});
        e.send(
            "workspace/didChangeConfiguration",
            json!({"settings": builds}),
        );
        e.open(&other);
        assert_eq!(e.hover(&soc, 8), "");
        let said: Vec<&Value> = (e.seen.iter())
            .filter(|n| n.method.starts_with("window/"))
            .map(|n| &n.params)
            .collect();
        let message = format!(
            "{}: fdtoverlay built it from {} and overlays, so dtective serves none of its sources",
            over.display(),
            dtb.display()
        );
        assert_eq!(said, [&json!({"type": 2, "message": message})]);
        e.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The MP135F-DK in the kernel build tests read: the pin conflict on the board file, a node
    /// and its driver from the SoC file, a value through a header's macro with what the schema
    /// says, a property the board deletes, a pin group dtc omits as unreferenced, a hint, and the
    /// line for an SoC file of other boards.
    #[test]
    fn serves_the_mp135_build() {
        let Some(build) = kernel::linux_build() else {
            return;
        };
        let dtb = build.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
        let st = real(&build.join("source/arch/arm/boot/dts/st"));
        let (board, soc) = (st.join("stm32mp135f-dk.dts"), st.join("stm32mp131.dtsi"));
        let pins = st.join("stm32mp13-pinctrl.dtsi");
        let mut e = Editor::start(&st, &dtb, true);
        for f in [&board, &soc, &pins] {
            e.open(f);
        }
        let found = e.diagnostics(&board);
        let conflict = (found.iter()).find(|d| d.message.starts_with("PA13 is also button-user's"));
        let conflict = conflict.unwrap_or_else(|| panic!("{found:?}"));
        let range = lsp::Range::new(lsp::Position::new(89, 3), lsp::Position::new(89, 8));
        assert_eq!(conflict.range, range);
        assert!(
            conflict.message.contains("in gpios at line 70"),
            "{}",
            conflict.message
        );

        let uart = e.hover(&soc, 443);
        let head = "/soc/serial@40010000&nbsp;&nbsp;&uart4  \n● okay · st,stm32h7-uart · serial";
        assert!(uart.starts_with(head), "{uart}");
        assert!(uart.contains("Driver&nbsp;&nbsp;[stm32-usart.c:"), "{uart}");
        assert!(uart.contains("), built (SERIAL_STM32=y)"), "{uart}");
        assert!(uart.contains("[stm32mp135f-dk.dts:570]("), "{uart}");
        assert!(uart.ends_with("&nbsp;&nbsp;build arm-multi\\_v7"), "{uart}");
        let block = e.hover(&board, 570);
        assert!(
            block.starts_with(head) && block.contains("[this file:570]("),
            "{block}"
        );
        let clocks = e.hover(&soc, 447);
        assert!(
            clocks.starts_with("clocks = \\<&rcc UART4\\_K\\>&nbsp;"),
            "{clocks}"
        );
        assert!(
            clocks.ends_with("Binding: required, st,stm32-uart.yaml"),
            "{clocks}"
        );
        let dmas = e.hover(&soc, 450);
        assert!(dmas.starts_with("dmas deleted&nbsp;"), "{dmas}");
        assert!(
            dmas.contains("deleted&nbsp;&nbsp;[stm32mp135f-dk.dts:570]("),
            "{dmas}"
        );
        assert_eq!(e.hover(&pins, 12), "");
        let hints = e.hints(&board);
        let led = "74: ● okay · leds-gpio.c · LEDS_GPIO=y".to_string();
        assert!(hints.contains(&led), "{hints:?}");

        e.open(&st.join("stm32mp157.dtsi"));
        e.hover(&board, 1);
        let told: Vec<&Value> = (e.seen.iter())
            .filter(|n| n.method == "window/showMessage")
            .map(|n| &n.params["message"])
            .collect();
        let message = "dtective serves the sources of stm32mp135f-dk.dtb; stm32mp157.dtsi is not \
                       one of them.";
        assert_eq!(told, [message]);
        e.stop();
    }
}
