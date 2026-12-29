FROM node:26.15.1-bookworm-slim AS build
WORKDIR /build
RUN npm install --global --ignore-scripts pnpm@11.5.1
COPY tsworkspace/package.json tsworkspace/pnpm-lock.yaml tsworkspace/pnpm-workspace.yaml ./
COPY tsworkspace/apps/console/package.json apps/console/
COPY tsworkspace/packages/proto/package.json packages/proto/
COPY tsworkspace/packages/connect-nats/package.json packages/connect-nats/
RUN --mount=type=cache,id=provider-demo-pnpm-v1,target=/pnpm/store \
    printf '%s\n' '@buf:registry=https://buf.build/gen/npm/v1/' > .npmrc \
    && pnpm --store-dir=/pnpm/store --filter @trogonai/console... install --frozen-lockfile --ignore-scripts
COPY tsworkspace/apps/console apps/console
COPY tsworkspace/packages/proto packages/proto
COPY tsworkspace/packages/connect-nats packages/connect-nats
RUN pnpm --filter @trogonstack/connect-nats build
RUN pnpm --filter @trogonai/console build

# Serve the built assets with the Node runtime dependencies only.
RUN node --input-type=module <<'JS'
import {readFileSync, writeFileSync} from 'node:fs';
const manifest = 'apps/console/package.json';
const pkg = JSON.parse(readFileSync(manifest));
delete pkg.devDependencies;
delete pkg.dependenciesMeta;
for (const name of Object.keys(pkg.dependencies)) {
    if (!name.startsWith('@opentelemetry/') && !['smol-toml', 'zod'].includes(name)) delete pkg.dependencies[name];
}
writeFileSync(manifest, JSON.stringify(pkg));
JS
RUN --mount=type=cache,id=provider-demo-pnpm-v1,target=/pnpm/store \
    pnpm --store-dir=/pnpm/store --filter @trogonai/console deploy --prod --offline --legacy /runtime

FROM node:26.15.1-bookworm-slim
WORKDIR /app
COPY --from=build /runtime/node_modules node_modules
COPY --from=build /build/apps/console/dist dist
# Only a Console with the scheduler configured loads this bundle.
COPY --from=build /build/apps/console/dist-server dist-server
COPY --from=build /build/apps/console/package.json ./
COPY --from=build /build/apps/console/dashboard.toml ./
COPY --from=build /build/apps/console/src/plan-deployment.ts src/
COPY --from=build /build/apps/console/src/event-ledger.ts src/
COPY --from=build /build/apps/console/src/worker-access.ts src/
COPY --from=build /build/apps/console/src/lib/dashboard-path.ts /build/apps/console/src/lib/dashboard-features.ts /build/apps/console/src/lib/service-bridge.ts src/lib/
COPY --from=build /build/apps/console/src/server src/server
COPY --from=build /build/apps/console/server/dist server/dist
COPY devops/docker/compose/provider-demo/setup.mjs ./
# The unprivileged runtime must also be able to read sources built with a private umask.
RUN chmod -R a+rX src dist-server setup.mjs
ENV TROGONAI_CONSOLE_CONFIG_FILE=/home/node/.local/share/trogonai/console/deployment.toml
USER node
RUN node --input-type=module -e "await import('./src/server/local-oauth.ts'); await import('./src/server/provider-console.ts'); await import('./dist-server/scheduler.js')"
CMD ["node", "src/server/start-local-oauth.ts"]
