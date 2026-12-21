"""List new non-alpha messages from two Buf JSON FileDescriptorSets."""

import re


def message_names(prefix, messages):
    for message in messages:
        if message.get("options", {}).get("mapEntry"):
            continue
        name = f"{prefix}.{message['name']}" if prefix else message["name"]
        yield name
        yield from message_names(name, message.get("nestedType", []))


def non_alpha_messages(descriptors):
    for file in descriptors["file"]:
        package = file.get("package", "")
        if re.fullmatch(r"v[0-9]+alpha[0-9]+", package.rpartition(".")[2]):
            continue
        yield from message_names(package, file.get("messageType", []))


def added_messages(base, head):
    return sorted(set(non_alpha_messages(head)).difference(non_alpha_messages(base)))
