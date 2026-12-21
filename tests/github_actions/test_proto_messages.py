import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / ".config/mise/lib"))
from proto_messages import added_messages


def schema(package, *messages, filename="service.proto"):
    return {"name": filename, "package": package, "messageType": list(messages)}


class ProtoMessagesTests(unittest.TestCase):
    def additions(self, base, head):
        return added_messages({"file": base}, {"file": head})

    def test_only_numbered_alpha_package_versions_are_exempt(self):
        packages = [
            "api.v1alpha1",
            "api.v22alpha12",
            "api.v1beta1",
            "api.v2",
            "api.v1alpha1.extra",
            "api.v1alpha",
            "api",
            "",
        ]
        head = [
            schema(package, {"name": "New"}, filename=f"{i}.proto")
            for i, package in enumerate(packages)
        ]
        self.assertEqual(
            self.additions([], head),
            [
                "New",
                "api.New",
                "api.v1alpha.New",
                "api.v1alpha1.extra.New",
                "api.v1beta1.New",
                "api.v2.New",
            ],
        )

    def test_promotion_is_an_addition(self):
        message = {"name": "Event"}
        self.assertEqual(
            self.additions(
                [schema("api.v1alpha1", message)], [schema("api.v1", message)]
            ),
            ["api.v1.Event"],
        )

    def test_existing_messages_can_move_files_change_fields_or_disappear(self):
        base = [schema("api.v1", {"name": "Event"}, {"name": "Gone"})]
        head = [
            schema(
                "api.v1",
                {"name": "Event", "field": [{"name": "id"}]},
                filename="moved.proto",
            )
        ]
        self.assertEqual(self.additions(base, head), [])

    def test_nested_additions_exclude_synthetic_map_entries(self):
        base = [schema("api.v1", {"name": "Event"})]
        event = {
            "name": "Event",
            "nestedType": [
                {"name": "TagsEntry", "options": {"mapEntry": True}},
                {"name": "Detail", "nestedType": [{"name": "Value"}]},
            ],
        }
        self.assertEqual(
            self.additions(base, [schema("api.v1", event)]),
            ["api.v1.Event.Detail", "api.v1.Event.Detail.Value"],
        )


if __name__ == "__main__":
    unittest.main()
