"""Runs the bridge against the real `modal` package with its network calls replaced.

Every replaced call first binds its arguments to the real SDK signature and runs the SDK's own name and tag checks,
so an argument, a sandbox name or a tag the installed SDK would refuse fails here without reaching Modal. Usage is the
bridge's own: `sdk_contract.py <bridge script> <op>`, with the request on stdin.
"""

import inspect
import runpy
import sys

import modal
from modal._utils.name_utils import check_object_name, check_tag_dict


def _checked(real, answer):
    signature = inspect.signature(real)

    def call(*args, **kwargs):
        signature.bind(*args, **kwargs)
        return answer(*args, **kwargs)

    return staticmethod(call)


class _App:
    app_id = "ap-contract"


class _Sandbox:
    def __init__(self, object_id):
        self.object_id = object_id

    def poll(self):
        inspect.signature(modal.Sandbox.poll).bind(self)
        return None

    def terminate(self, **kwargs):
        inspect.signature(modal.Sandbox.terminate).bind(self, **kwargs)
        return 137 if kwargs.get("wait") else None


def _create(*args, **kwargs):
    if kwargs.get("name") is not None:
        check_object_name(kwargs["name"], "Sandbox")
    if kwargs.get("tags"):
        check_tag_dict(kwargs["tags"])
    return _Sandbox("sb-contract")


def _list(**kwargs):
    if kwargs.get("tags"):
        check_tag_dict(kwargs["tags"])
    return iter([_Sandbox("sb-listed")])


class _Image:
    object_id = "im-contract"


modal.App.lookup = _checked(modal.App.lookup, lambda *args, **kwargs: _App())
modal.Image.from_registry = _checked(modal.Image.from_registry, lambda *args, **kwargs: _Image())
modal.Image.from_id = _checked(modal.Image.from_id, lambda *args, **kwargs: _Image())
modal.Sandbox.create = _checked(modal.Sandbox.create, _create)
modal.Sandbox.from_id = _checked(modal.Sandbox.from_id, lambda sandbox_id, **kwargs: _Sandbox(sandbox_id))
modal.Sandbox.list = _checked(modal.Sandbox.list, _list)

script = sys.argv[1]
sys.argv = sys.argv[1:]
runpy.run_path(script, run_name="__main__")
