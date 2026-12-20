# shellcheck shell=bash
# Sourced by the CI tasks that run the harness tests outside `bazel test //...`.
# The tests compare the modes of files that the host and the fixtures write, so
# they need one umask whatever the runner's default is.
umask 0022
