#!/bin/bash
set -euo pipefail

mkdir -p /logs/verifier

if [ ! -f /workspace/answer.txt ]; then
    echo "answer.txt is missing"
    echo 0 > /logs/verifier/reward.txt
    exit 0
fi

if [ "$(cat /workspace/answer.txt)" != "harbor-smoke-ok" ]; then
    echo "answer.txt has the wrong contents"
    cat /workspace/answer.txt
    echo 0 > /logs/verifier/reward.txt
    exit 0
fi

echo 1 > /logs/verifier/reward.txt
