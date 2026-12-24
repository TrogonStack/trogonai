def _runfile_path(file):
    if file.short_path.startswith("../"):
        return "$TEST_SRCDIR/" + file.short_path[3:]
    return "$TEST_SRCDIR/$TEST_WORKSPACE/" + file.short_path

def _protowit_test_impl(ctx):
    launcher = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        launcher,
        """#!/usr/bin/env bash
set -euo pipefail
buf_binary="%s"
export PATH="${buf_binary%%/*}:$PATH"
# The schemas import registry modules. Buf reads them from the pinned archive, so
# the test needs no network.
export BUF_CACHE_DIR="$TEST_TMPDIR/buf"
mkdir -p "$BUF_CACHE_DIR"
tar -xf "%s" -C "$BUF_CACHE_DIR"
export GO_TEST_RUN_FROM_BAZEL=1
exec "%s" "$@"
""" % (
            _runfile_path(ctx.executable.buf),
            _runfile_path(ctx.file.buf_cache),
            _runfile_path(ctx.executable.test_binary),
        ),
        is_executable = True,
    )

    runfiles = ctx.runfiles(
        files = [
            ctx.executable.buf,
            ctx.executable.test_binary,
            ctx.file.buf_cache,
            ctx.file.go_mod,
        ] + ctx.files.buf_module + ctx.files.schemas,
    )
    runfiles = runfiles.merge(ctx.attr.buf[DefaultInfo].default_runfiles)
    runfiles = runfiles.merge(ctx.attr.test_binary[DefaultInfo].default_runfiles)

    return [
        DefaultInfo(executable = launcher, runfiles = runfiles),
        ctx.attr.test_binary[RunEnvironmentInfo],
        coverage_common.instrumented_files_info(
            ctx,
            dependency_attributes = ["test_binary"],
            extensions = ["go"],
        ),
    ]

protowit_test = rule(
    implementation = _protowit_test_impl,
    test = True,
    attrs = {
        "test_binary": attr.label(executable = True, cfg = "target", mandatory = True),
        "buf": attr.label(executable = True, cfg = "exec", allow_single_file = True, mandatory = True),
        "buf_module": attr.label_list(allow_files = True, mandatory = True),
        "buf_cache": attr.label(allow_single_file = True, mandatory = True),
        "schemas": attr.label(allow_files = True, mandatory = True),
        "go_mod": attr.label(allow_single_file = True, mandatory = True),
    },
)
