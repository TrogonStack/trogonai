#!/bin/sh
# Runs the real bridge script against the real `modal` package, with its network calls replaced by checks against the
# SDK's own signatures and validators. TROGON_SANDBOX_MODAL_SDK_PYTHON names an interpreter that has `modal` installed.
exec "$TROGON_SANDBOX_MODAL_SDK_PYTHON" -I "$(dirname "$0")/sdk_contract.py" "$@"
