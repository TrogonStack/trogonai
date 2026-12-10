#!/bin/bash
# Reward 0 stands if grade.py cannot finish.
mkdir -p /logs/verifier
echo 0 > /logs/verifier/reward.txt
exec python3 /tests/grade.py /tests /workspace /opt/realrepo/base /logs/verifier
