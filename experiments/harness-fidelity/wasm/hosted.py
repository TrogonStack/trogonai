"""A fresh Wasmtime store per call. No WASI, ambient filesystem or default network."""

import base64
import json
import time

import wasmtime
from wasmtime import component

import run

WASM = run.OUT / "hosted.wasm"
HOST = "trogon:trial/host-io@0.1.0"
FUEL = 8_000_000_000


def encode(value):
    return json.dumps(value, separators=(",", ":"), allow_nan=False)


class Hosted:
    def __init__(self):
        # Verify both plugs independently and bind the plan to the bytes compiled here.
        self.artifacts = run.inspect()
        surface = ["import " + HOST + ";", "export run: func(input: string) -> string;"]
        if run.world(WASM) != surface:
            raise RuntimeError("unexpected hosted imports")
        relinked = run.OUT / "hosted-relinked.wasm"
        args = ["wac", "plug", run.OUT / "hosted.component.wasm"]
        for plug in run.PLUGS.values():
            args.extend(["--plug", plug])
        run.output(*args, "-o", relinked)
        blob = WASM.read_bytes()
        if blob != relinked.read_bytes():
            raise RuntimeError("unexpected hosted bindings")
        self.artifact = run.digest(blob)
        self.artifacts[WASM.name] = {"world": surface, "sha256": self.artifact}
        config = wasmtime.Config()
        config.wasm_component_model = True
        config.consume_fuel = True
        config.cache = True
        config.max_wasm_stack = 1536 * 1024
        self.engine = wasmtime.Engine(config)
        self.component = component.Component(self.engine, blob)

    def invoke(self, data, *, events=(), policy=None, nonce="", post=None):
        stream = (
            base64.urlsafe_b64encode(event).rstrip(b"=").decode() for event in events
        )
        with (
            wasmtime.Store(self.engine) as store,
            component.Linker(self.engine) as linker,
        ):
            store.set_fuel(FUEL)
            store.set_limits(memory_size=256 * 1024 * 1024)
            with linker.root() as root, root.add_instance(HOST) as host:
                host.add_func("next-event", lambda _: next(stream, None))
                host.add_func("policy", lambda _: policy() if policy else "")
                host.add_func("now", lambda _: int(time.time()))
                host.add_func("challenge", lambda _: nonce)
                host.add_func("post", lambda _, body: post(body) if post else b"")
            instance = linker.instantiate(store, self.component)
            call = instance.get_func(store, "run")
            raw = call(store, data)
            call.post_return(store)
        return json.loads(bytes.fromhex(raw), object_pairs_hook=run._unique)
