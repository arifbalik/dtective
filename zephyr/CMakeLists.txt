# Adds the dtective build target, which opens dtective on this build the way menuconfig opens menuconfig.
# A shared target is also forwarded by sysbuild, so `west build -t dtective` reaches the application image.
# It runs dtective through the west command's script, which finds it the way `west dtective` does.
zephyr_custom_target_shared(dtective
  ${PYTHON_EXECUTABLE} ${CMAKE_CURRENT_LIST_DIR}/west_dtective.py ${APPLICATION_BINARY_DIR}
  WORKING_DIRECTORY ${APPLICATION_BINARY_DIR}
  USES_TERMINAL
)
