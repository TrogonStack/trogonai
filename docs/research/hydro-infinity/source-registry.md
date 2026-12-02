# Source registry and frozen evidence

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md).

Captured UTC: 2026-11-06T10:03:11.054349+00:00

Upstream commit: `e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8`. This snapshot is evidence, not release provenance.

Source IDs used throughout this study resolve here. Upstream links point to the reviewed commit. A repository link through commit `571b7d4f` is pinned: it shows the file as it was at that commit, so it can show code older than the current contract. A repository link through `main`, or a relative link into this documentation, follows the current file. Neither kind is guaranteed to match the state reviewed on the research date. A line range after a source ID was recorded on the research date and can be offset from the same material in the linked file. Supporting indexed files were not necessarily exhaustively reviewed.

## Infinity

| ID | Source | SHA-256 | Lines |
| --- | --- | --- | --- |
| U01 | [README.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/README.md) | `38626d1a2e6aa1399277377b1171df0cf47ad1ededd7c1e91d22f137de354135` | 31 |
| U02 | [crates/infinity-agent-core/src/event_processor.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/event_processor.rs) | `056f8b04827e6abadd4bb61fc27339fe7d5caa10527027e66718c6eaaab449e0` | 5209 |
| U03 | [crates/infinity-agent-core/src/system/thread.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/thread.rs) | `3b94fba6a9958de071fb9647f4fa5a925f3b239fb9a67cc5e2c4b49dff596972` | 724 |
| U04 | [crates/infinity-agent-core/src/system/local/router.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/router.rs) | `4555329cf454857446b734f9e30a0468cc53b4ad3a822177a5581b320fd68651` | 592 |
| U05 | [crates/infinity-agent-core/src/system/local/driver.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/driver.rs) | `226aa0107e3dee06d94cc94a85e2e6d0a569b3741815b3a1247b7c9bb189b126` | 536 |
| U06 | [crates/infinity-agent-core/src/traits.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/traits.rs) | `c5124a7fbd2ecd51e9f041d2257c7674a7761398cf82b1e665355392f8246b0a` | 320 |
| U07 | [crates/infinity-agent-core/src/system/defer.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/defer.rs) | `03cee7a4b172b1ca5ac055a63438f708b62b01e9c94a158bb5d1bd8f9cf120d0` | 82 |
| U08 | [crates/infinity-agent-core/examples/agent_scale.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/examples/agent_scale.rs) | `86099c04998d42a1ed6136530551b0fb04e713f8562a004bd496ed7ba82dcd4c` | 322 |
| U09 | [crates/infinity-rap-bridge/src/lib.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-rap-bridge/src/lib.rs) | `a4e8af2ffe0c0647047e96062aefec07358974cf0615693f657174062f7c32ef` | 375 |
| U10 | [crates/rap-protocol/src/lib.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-protocol/src/lib.rs) | `ec680e8095f9fa66759bb79ab32163ad191432c6211c626f5a743d74a04269b6` | 392 |
| U11 | [crates/rap-client/src/callback_server.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/callback_server.rs) | `19f378e31bb47605f548b96dd94209f0012604623889c1421636f6e510e4f6e9` | 132 |
| U12 | [crates/infinity-agent-core/src/tools/rap_tool.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/rap_tool.rs) | `a3b3fe1e31e50e4b87b1cfd5b9c549bc5fc6589bf5be1d1041e7fdd09c156b16` | 393 |
| U13 | [crates/infinity-agent-core/src/system/observer.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/observer.rs) | `d3b8e66ca4a8891ac99af9a3e4bc4a6e603faa7bb27f056619df980cd1dffb90` | 103 |
| U14 | [crates/infinity-agent-core/src/system/events.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/events.rs) | `4b34c24872637e0d2832a44997e5a54c5115062abc281f0cde3fd921349312f4` | 88 |
| U15 | [crates/infinity-agent-core/src/system/config.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/config.rs) | `7e3db1fbc4d6543a47c158c0bc2c8e014d4ed068cbb5caeaaa5b551d6cdce2a0` | 63 |
| U16 | [crates/infinity-agent-core/src/system/model.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/model.rs) | `2e95804d1136d7eab5c02237c02c9315bb526a52d06545db8a8fa8f7223f7e04` | 71 |
| U17 | [crates/infinity-agent-core/src/tools/thread.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/thread.rs) | `c94bd670fb93ee36c251caf2a9eaffdc00f177ac2f06d712c846819882fdc9e4` | 671 |
| U18 | [crates/infinity-agent-lambda/src/event_handler.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/event_handler.rs) | `c29f8386af0b54ba77d32993dc18a168006c37819f278211a8c4602e6e5ed89e` | 369 |
| U19 | [crates/infinity-agent-lambda/src/conversation_history.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/conversation_history.rs) | `ff2cfe33f4b922dc5b2c1e94cf09b28c90ac3e27af3745d9b91918de3e5ff9d6` | 510 |
| U20 | [crates/infinity-agent-lambda/src/state_store.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/state_store.rs) | `621e27dd95274cade866896aca370c0a76826646f672d6d3b40b76773b201c81` | 293 |
| U21 | [crates/infinity-agent-lambda/src/bin/rap-receiver.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/bin/rap-receiver.rs) | `7a8d26e0d6f4953346cc12d9e6e0f50ada6515b7981995fb7f1af8ae0958749b` | 136 |
| U22 | [agent/lib/infinity-agents/index.ts](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/agent/lib/infinity-agents/index.ts) | `79adb020d01285d08b703883fe0d85e1ecda15f9c0b7504a8648e0149395ae4e` | 338 |
| U23 | [crates/infinity-daemon/src/memory_store.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/memory_store.rs) | `0a492cd3c8c19c051d0cb0a867847d11df85b2ce1761faf1042f05e9befcb3c7` | 1631 |
| U24 | [crates/infinity-daemon/src/session_store.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/session_store.rs) | `141ab22e4ce3bf398ecae859c03d1f6ee547803a6db0a1aafe2cc2b2922273f1` | 186 |
| U25 | [crates/infinity-mcp-bridge/src/lib.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-mcp-bridge/src/lib.rs) | `fa7deff9caedf18bbb4fd3a4fd06c03524f3536e9bfc30d4da3d3cadb33b896d` | 797 |
| U26 | [crates/sandbox-local/src/backend.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-local/src/backend.rs) | `b0a8a31ba6ff0d855116539e02b5c1b9e297589e48f4385581c552ba7d51de76` | 580 |
| U27 | [crates/sandbox-core/src/server.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-core/src/server.rs) | `b36c591723a307847e6f5fe102b00c5321fc87f9df8b3019b9fa64f98f4e6f97` | 2794 |
| U28 | [crates/infinity-agent-core/Cargo.toml](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/Cargo.toml) | `b7d75c4044b6e8ea1958b7ced5e811657110d501a3af3a780123c1802432bbf6` | 37 |
| U29 | [crates/infinity-slack-dataflow/Cargo.toml](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-slack-dataflow/Cargo.toml) | `e1d2a3f5dca3ff0ef5bd265b98f7b7f22db2498813f10a4a375791129f3489bf` | 47 |
| U30 | [docs/docs/infinity-runtime/architecture.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/infinity-runtime/architecture.md) | `0b5d91baebab54626b4ccbd8f68d7ef78b2a79c0eee9812a2f788bdbe39a77eb` | 126 |
| U31 | [docs/docs/infinity-runtime/agent-systems/step-mode.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/infinity-runtime/agent-systems/step-mode.md) | `08f7bdb92c88a60aaafd3fda312fa13f2b01eb7db5ba0c15739eb60f75afbaf3` | 162 |
| U32 | [docs/docs/rap/spec/basic/transport.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec/basic/transport.md) | `e4727d4377ba26eaaeed9ddc480de137cdaacffb591db99cb00769d54b6e1140` | 89 |
| U33 | [docs/docs/rap/spec/basic/tool-invocation.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec/basic/tool-invocation.md) | `181c78e6260dd668452c1198de296dd1ae1dfe923d5954f9d3c221cf7cf41388` | 87 |
| U34 | [docs/docs/rap/spec/basic/tool-result.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec/basic/tool-result.md) | `94964610d81b4d6522edc5f6e4979de13bbaf0e850fcb63952ef3634b780b7ac` | 242 |
| U35 | [docs/docs/rap/spec/server/subscription-events.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec/server/subscription-events.md) | `271067d35a1a013d9f331c2fbdd04bed182dfb00e6df9ddb45fcfdbc3c3d6301` | 173 |
| U36 | [docs/docs/rap/spec/basic/tool-cancellation.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec/basic/tool-cancellation.md) | `ed5b4701a0353a2b22ade44049a09edc10d5fb94dd505652a561db077151cb0f` | 93 |
| U37 | [docs/docs/rap/spec/basic/migration.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec/basic/migration.md) | `86392d73d1f854eeb551de97b74de30ab0f40f4390c72ffd5ae2f5f5d8372bba` | 105 |
| U38 | [docs/docs/infinity-code/coding-with-git.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/infinity-code/coding-with-git.md) | `af69d7d37abb5a322918ce2cdd64d0d3026352215ae29de697ff4948024c9764` | 118 |
| U39 | [docs/docs/infinity-code/coding-with-jj.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/infinity-code/coding-with-jj.md) | `98ee01f0a619d99d2daeacec5f22c2105e5ce90343d816abc44bedf53ddf3035` | 116 |
| U40 | [docs/docs/infinity-code/background-agents.md](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/infinity-code/background-agents.md) | `6175560a8247726a4e55c9234602f2632fb6404e641ffc720af3940ffdffda62` | 59 |
| U41 | [crates/rap-client/src/http.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-client/src/http.rs) | `5c667a31e98b0b7b3b9dfdd1635511bf6b211d18629695f258ad65d1df263b85` | 148 |
| U44 | [crates/infinity-agent-core/src/system/tests.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/tests.rs) | `d78392d8489fa6f3284b031726434d83152cf268e5fadac0de85c0b067f8613c` | 2199 |
| U45 | [crates/sandbox-local/tests/subagent_no_squash.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/sandbox-local/tests/subagent_no_squash.rs) | `7624be1000bf7db18c10fbf74d39a2f4c20a199b5099b645bc0155bff92a7c37` | 150 |
| U46 | [crates/infinity-daemon/src/migrate.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-daemon/src/migrate.rs) | `c93821827a28a830958c81d42a04eb4b2536c24f04c11e4ad9eb083d0b7424fc` | 428 |
| U47 | [crates/infinity-agent-core/src/tools/mod.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/tools/mod.rs) | `d73c7142e613ee73ce52b700d3c741cc6cd8629f0f2c670bdfe8f16afd8ca694` | 143 |
| U48 | [crates/infinity-agent-core/src/system/builder.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/builder.rs) | `c4c684f5d7189eba1bc3a511dc421b79c3e2f1011dd4c8b9157d511ccd9acd71` | 712 |
| U49 | [crates/infinity-agent-core/src/stores.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/stores.rs) | `5e6e5eae9dc9c56a7f045f6feace78123c60ad21e685283729fced155e841c30` | 768 |
| U50 | [crates/infinity-rap-bridge/src/callback.rs](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-rap-bridge/src/callback.rs) | `c55e4a892ef6a610c0ea0f8a08ccc6335368bac65369548950acf0449d70ba53` | 329 |
| U51 | [crates/rap-protocol/Cargo.toml](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/rap-protocol/Cargo.toml) | `19dc3c2ff751ca8d299d84e2ef2dafe4c34f4c4821f465e848561e235918c416` | 21 |

## trogonai

| ID | Source |
| --- | --- |
| F01 | Repository agent instructions |
| F02 | [Harness architecture](../../architecture/harness.md) |
| F03 | [Cargo.toml](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/Cargo.toml) |
| F04 | [docs/reference/embedding.md](../../reference/harness/embedding.md) |
| F05 | [docs/reference/component-delivery.md](../../reference/harness/component-delivery.md) |
| F06 | [trogonai-harness-host/src/journal.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-host/src/journal.rs) |
| F07 | [trogonai-harness-host/src/handoff.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-host/src/handoff.rs) |
| F08 | [trogonai-harness-agent/src/portable_journal.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/portable_journal.rs) |
| F09 | [trogonai-harness-agent/src/portable_journal/state.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/portable_journal/state.rs) |
| F10 | [trogonai-harness-acp/src/session_journal.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/session_journal.rs) |
| F11 | [trogonai-harness-acp/src/worker_handoff.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/worker_handoff.rs) |
| F12 | [trogonai-harness-acp/src/embedding.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/embedding.rs) |
| F13 | [trogonai-harness-acp/src/durable_event_replay.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/durable_event_replay.rs) |
| F14 | [trogonai-harness-agent/src/parallel_execution.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/parallel_execution.rs) |
| F15 | [trogonai-harness-agent/src/tool_batch.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/tool_batch.rs) |
| F16 | [trogonai-harness-agent/src/runtime_deps.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/runtime_deps.rs) |
| F17 | [trogonai-harness-subagent/src/authority.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/authority.rs) |
| F18 | [`trogonai-harness-subagent/src/scheduler_persistence.rs`](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/scheduler_persistence.rs) |
| F19 | [trogonai-harness-wasmtime-host/src/mcp_broker.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/mcp_broker.rs) |
| F20 | [trogonai-harness-wasmtime-host/src/persistence_resources.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/persistence_resources.rs) |
| F21 | [wit/scheduler-transactions.wit](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/scheduler-transactions.wit) |
| F22 | [wit/embed.wit](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/wit/embed.wit) |
| F23 | [trogonai-harness-agent/tests/portable_session_journal.rs](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) |
| F24 | [trogonai-harness-wasmtime-host/tests/journal_epoch_fencing.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/journal_epoch_fencing.rs) |
| F25 | [trogonai-harness-wasmtime-host/tests/guest_queue_crash_acceptance.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/guest_queue_crash_acceptance.rs) |
| F26 | [trogonai-harness-wasmtime-host/tests/wasm_resource_acceptance.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/wasm_resource_acceptance.rs) |
| F27 | [trogonai-harness-wasmtime-host/tests/wasm_owner_capacity_acceptance.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/wasm_owner_capacity_acceptance.rs) |
| F28 | [docs/how-to/docker-execution.md](../../how-to/harness/docker-execution.md) |
| F29 | [trogonai-harness-wasmtime-host/src/lib.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/lib.rs) |
| F30 | [trogonai-harness-wasmtime-host/tests/mcp_broker.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/mcp_broker.rs) |
| F31 | [trogonai-harness-agent/Cargo.toml](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/Cargo.toml) |
| F32 | [trogonai-harness-host/Cargo.toml](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-host/Cargo.toml) |
| F33 | [trogonai-harness-types/src/result.rs](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-types/src/result.rs) |
