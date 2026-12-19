FROM local/harness-fidelity:67a9683-7cf495d
COPY data/ /opt/pi/packages/ai/src/providers/data/
RUN node packages/ai/scripts/check-model-data.ts
