# Debian 13 ships Python 3.13, the interpreter the suite's test ids were
# recorded with. The packages match the original rig's image.
FROM debian:trixie-slim

RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends \
      python3 python3-pip python3-venv git ripgrep ca-certificates curl jq procps \
 && rm -rf /var/lib/apt/lists/*

RUN pip3 install -q --no-cache-dir --break-system-packages \
      pytest==8.4.2 numpy==2.5.5 scipy==1.18.1 typing_extensions==4.16.0 \
      simplejson==4.3.0 duckdb==2.0.1 pandas==3.1.2

# The workspace is the pre-fix tree as a one-commit repository, so the
# upstream history (and the fix) is not there to find. /opt/realrepo/base
# keeps a copy for grading: the verifier runs in a fresh container from this
# image, so the copy there is one the agent never touched.
RUN git init -q /tmp/upstream \
 && git -C /tmp/upstream fetch -q --depth 1 https://github.com/more-itertools/more-itertools d92f081a089714e0aa92434c797fdd1a06da1290 \
 && mkdir /workspace \
 && git -C /tmp/upstream archive FETCH_HEAD | tar -x -C /workspace \
 && rm -rf /tmp/upstream \
 && cd /workspace \
 && git init -q -b main \
 && git add -A \
 && git -c user.name=bench -c user.email=bench@example.invalid commit -q -m base \
 && mkdir -p /opt/realrepo \
 && cp -a /workspace /opt/realrepo/base

WORKDIR /workspace
