"""Run the closed shell proof in the inspected, fully linked guest."""

import json

import run


def main():
    artifact = run.inspect()[run.WASM.name]["sha256"]
    result = run.guest({}, prefix="shell-", artifact=artifact)
    if result.get("passed") is not True or len(result.get("cases", [])) != 14:
        raise RuntimeError(f"shell proof failed: {result}")
    print(json.dumps({"artifact": artifact, **result}, indent=2))


if __name__ == "__main__":
    main()
