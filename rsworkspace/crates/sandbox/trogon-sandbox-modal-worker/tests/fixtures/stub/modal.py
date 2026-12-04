"""A stand-in for the `modal` package, just enough for the bridge to run against.

The calls the bridge makes keep the keyword-only signatures of the SDK release the worker image pins (1.5.5), so an
argument the SDK would reject fails here too. `tests/sdk_contract.rs` checks the same calls against the real SDK.
"""


class NotFoundError(Exception):
    pass


class exception:  # noqa: N801 - mirrors the `modal.exception` module
    NotFoundError = NotFoundError


class _Reader:
    def __init__(self, text):
        self._text = text

    def read(self):
        return self._text


class _Process:
    stdout = _Reader("out")
    stderr = _Reader("err")

    def wait(self):
        return 0


class _Filesystem:
    def make_directory(self, path, create_parents=False):
        pass

    def write_bytes(self, data, path):
        pass


class _Tunnel:
    def __init__(self, url):
        self.host = "h.modal.host"
        self.port = 443
        self.url = url


class _Image:
    object_id = "im-1"

    @staticmethod
    def from_registry(reference):
        return _Image()

    @staticmethod
    def from_id(image_id):
        return _Image()


class _App:
    def __init__(self, app_id):
        self.app_id = app_id

    @staticmethod
    def lookup(name, *, client=None, environment_name=None, create_if_missing=False):
        if name == "missing-app" and not create_if_missing:
            raise NotFoundError("no such app")
        return _App("ap-" + name)


class Sandbox:
    def __init__(self, object_id):
        self.object_id = object_id
        self.filesystem = _Filesystem()

    @staticmethod
    def create(
        *args,
        app=None,
        name=None,
        tags=None,
        image=None,
        env=None,
        timeout=300,
        workdir=None,
        region=None,
        cpu=None,
        memory=None,
        block_network=False,
        outbound_cidr_allowlist=None,
        encrypted_ports=(),
        environment_name=None,
    ):
        return Sandbox("sb-1")

    @staticmethod
    def list(*, app_id=None, tags=None, client=None):
        if app_id == "ap-test-app" and tags == {"trogon.attempt": "found"}:
            yield Sandbox("sb-tagged")

    @staticmethod
    def from_id(object_id):
        if object_id == "sb-missing":
            raise NotFoundError("no such sandbox")
        return Sandbox(object_id)

    def poll(self):
        return 0 if self.object_id == "sb-done" else None

    def exec(self, *command):
        return _Process()

    def terminate(self, *, wait=False):
        return 137 if wait else None

    def tunnels(self, timeout=50):
        return {8080: _Tunnel("https://h.modal.host"), 9090: _Tunnel(lambda: "https://h.modal.host:9090")}

    def snapshot_filesystem(self, timeout, ttl):
        return _Image()


class Image(_Image):
    pass


App = _App
