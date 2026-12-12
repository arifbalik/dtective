# Adds the dtective build target, which opens dtective on this build the way menuconfig opens menuconfig.
# A shared target is also forwarded by sysbuild, so `west build -t dtective` reaches the application image.
# It runs dtective through the west command's script, which finds it the way `west dtective` does.
zephyr_custom_target_shared(dtective
  ${PYTHON_EXECUTABLE} ${CMAKE_CURRENT_LIST_DIR}/west_dtective.py ${APPLICATION_BINARY_DIR}
  WORKING_DIRECTORY ${APPLICATION_BINARY_DIR}
  USES_TERMINAL
)

# Runs every compile and link through `dtective wrap`, which passes the output on unchanged and, when the command
# fails on a devicetree error, explains it below. It takes the dtective on PATH, else the one `west dtective` keeps
# for this module's version, and only when that binary has `wrap`. DTECTIVE_WRAP=n, in CMake or the environment,
# turns it off.
zephyr_get(DTECTIVE_WRAP)
if(DEFINED DTECTIVE_WRAP AND NOT DTECTIVE_WRAP)
  return()
endif()
file(STRINGS ${CMAKE_CURRENT_LIST_DIR}/../Cargo.toml version REGEX "^version = " LIMIT_COUNT 1)
string(REGEX REPLACE "^version = \"(.*)\"" "\\1" version "${version}")
# As Python's Path.home() finds it.
if(DEFINED ENV{XDG_CACHE_HOME})
  set(cache $ENV{XDG_CACHE_HOME})
elseif(WIN32)
  file(TO_CMAKE_PATH "$ENV{USERPROFILE}/.cache" cache)
else()
  set(cache $ENV{HOME}/.cache)
endif()
find_program(DTECTIVE dtective PATHS ${cache}/dtective/${version}/bin)
if(DTECTIVE)
  execute_process(COMMAND ${DTECTIVE} wrap -- ${CMAKE_COMMAND} -E true
    RESULT_VARIABLE ret OUTPUT_QUIET ERROR_QUIET)
endif()
if(NOT DTECTIVE OR NOT ret EQUAL 0)
  return()
endif()
message(STATUS "dtective explains devicetree errors in this build: ${DTECTIVE}")
foreach(rule COMPILE LINK)
  get_property(launcher GLOBAL PROPERTY RULE_LAUNCH_${rule})
  set_property(GLOBAL PROPERTY RULE_LAUNCH_${rule}
    "\"${DTECTIVE}\" wrap --build \"${CMAKE_BINARY_DIR}\" -- ${launcher}")
endforeach()
