"""Exercise finite provider authoring alternatives and independent settings."""

from copy import deepcopy
from dataclasses import dataclass
import importlib.util
from itertools import combinations, islice, permutations, product
import json
from pathlib import Path
import subprocess
import unittest
from uuid import UUID


spec = importlib.util.spec_from_file_location(
    "provider_roundtrip", Path(__file__).with_name("test_roundtrip.py")
)
roundtrip = importlib.util.module_from_spec(spec)
spec.loader.exec_module(roundtrip)

PACKAGE = "trogonai.model_access.provider_management.v1alpha1."
API_FORMATS = (
    "PROVIDER_API_FORMAT_OPENAI_CHAT_COMPLETIONS",
    "PROVIDER_API_FORMAT_OPENAI_RESPONSES",
    "PROVIDER_API_FORMAT_ANTHROPIC_MESSAGES",
    "PROVIDER_API_FORMAT_GEMINI_GENERATE_CONTENT",
    "PROVIDER_API_FORMAT_BEDROCK_MODEL_INVOKE",
    "PROVIDER_API_FORMAT_BEDROCK_CONVERSE",
    "PROVIDER_API_FORMAT_GOOGLE_GENERATE_CONTENT",
    "PROVIDER_API_FORMAT_GOOGLE_RAW_PREDICT",
    "PROVIDER_API_FORMAT_SYSTEM_ONE",
    "PROVIDER_API_FORMAT_OPENAI_DECISIONS",
)
OUTPUT_LIMITS = (
    {},
    {"outputLimit": "OPEN_AI_OUTPUT_LIMIT_FIELD_INFER_FROM_MODEL"},
    {"outputLimit": "OPEN_AI_OUTPUT_LIMIT_FIELD_MAX_TOKENS"},
    {"outputLimit": "OPEN_AI_OUTPUT_LIMIT_FIELD_MAX_COMPLETION_TOKENS"},
)


@dataclass(frozen=True)
class OneofBoundary:
    message: str
    name: str
    required: bool
    common: dict
    arms: dict


class ProviderManagementCombinationsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        harness = roundtrip.ProviderManagementRoundtripTest
        cls.addClassCleanup(harness.doClassCleanups)
        harness.setUpClass()
        cls.codec = harness()
        cls.fixtures = {fixture["name"]: fixture["payload"] for fixture in harness.fixtures}

    def fixture(self, name):
        return deepcopy(self.fixtures[name])

    def test_provider_credential_history_is_independent_of_webhook_ingress(self):
        files = json.loads(self.codec.descriptor.read_text())["file"]
        for source, forbidden in (
            ("trogonai.model_access.", "trogonai/gateway/"),
            ("trogonai.gateway.", "trogonai/model_access/"),
        ):
            for file in files:
                if file.get("package", "").startswith(source):
                    for dependency in file.get("dependency", []):
                        self.assertFalse(dependency.startswith(forbidden), file["name"])

        # Events carry only reference identity, what derived it, and the
        # confirmed custody version.
        fields = [("owner_id", "TYPE_STRING"), ("credential_id", "TYPE_STRING"), ("tenant", "TYPE_STRING")]
        origin = [
            ("identity_version", "TYPE_ENUM"),
            ("provider_id", "TYPE_STRING"),
            ("base_url", "TYPE_STRING"),
            ("secret_ref", "TYPE_STRING"),
        ]
        for event, expected in (
            ("ProviderCredentialWriteRequested", fields + origin),
            ("ProviderCredentialActivated", fields + [("version", "TYPE_UINT64")]),
        ):
            message = self.codec.messages["trogonai.model_access.provider_credentials.v1alpha1." + event]
            self.assertEqual([(field["name"], field["type"]) for field in message["field"]], expected)

    def test_session_turn_contracts(self):
        for suffix, limits in (
            ("Request", {"prompt": 3072}),
            ("Response", {"model": 512, "text": 65536}),
        ):
            message_type = PACKAGE + "RunSessionTurn" + suffix
            control = self.fixture("session-turn-" + suffix.lower())
            fields = {
                field["jsonName"]: field for field in self.codec.messages[message_type]["field"]
            }
            for name in control:
                with self.subTest(message=suffix, required=name):
                    self.assertEqual(
                        fields[name]["options"]["features"]["fieldPresence"], "LEGACY_REQUIRED"
                    )

            turn_id = UUID(control["turnId"])
            self.assertEqual(str(turn_id), control["turnId"])
            self.assertNotEqual(turn_id.int, 0)
            cases = [
                ("turnId", str(UUID(int=0)), "provider_session.turn_id.non_nil"),
                ("turnId", str(turn_id).upper(), "string.pattern"),
                ("turnId", turn_id.hex, "string.pattern"),
                ("turnId", "not-a-uuid", "string.uuid"),
                ("expectedRevision", "0", "uint64.gt"),
                ("expectedRevision", "1", "valid"),
                ("expectedRevision", "-1", "parse_error"),
                ("expectedRevision", str(1 << 64), "parse_error"),
            ]
            for field, limit in ({"parentNodeId": 256, "connectionId": 256} | limits).items():
                prefix = "bedrock/" if field == "model" else ""
                maximum = prefix + "é" * ((limit - len(prefix)) // 2)
                cases.extend(
                    [
                        (field, "", "string.min_bytes"),
                        (field, maximum, "valid"),
                        (field, maximum + "x", "string.max_bytes"),
                    ]
                )

            results = self.codec.validation_results(
                [
                    {"type": message_type, "payload": control | {field: value}}
                    for field, value, _ in cases
                ]
            )
            for (field, value, expected), result in zip(cases, results, strict=True):
                with self.subTest(
                    message=suffix, field=field, size=len(value.encode()), rule=expected
                ):
                    if expected in ("valid", "parse_error"):
                        self.assertEqual(result["kind"], expected, result)
                    else:
                        self.assertEqual(result["kind"], "invalid", result)
                        selector = {
                            "ruleId": expected,
                            "fieldPath": [{"fieldName": fields[field]["name"]}],
                        }
                        self.assertTrue(
                            any(
                                self.codec.validator.violation_matches(selector, violation)
                                for violation in result["violations"]
                            ),
                            result,
                        )

    def test_managed_oauth2_authentication_and_capability_preserve_typed_values(self):
        for name in (
            "managed-oauth2-draft-connection-absent",
            "managed-oauth2-pinned-connection-bearer",
            "managed-oauth2-pinned-connection-header",
        ):
            with self.subTest(case=name):
                self.roundtrip_payload("ProviderAuthenticationSpecification", self.fixture(name))
        self.roundtrip_payload(
            "ProviderManagementSupport", self.fixture("managed-oauth2-capability-advertised")
        )

    def test_managed_oauth2_unknown_token_properties_do_not_parse(self):
        rejected = json.loads(
            (roundtrip.ROOT / "tests/proto/provider_management/rejected-json.json").read_text()
        )
        cases = [case for case in rejected if "unknownFields" in case]
        self.assertEqual(len(cases), 2)
        requests = []
        for case in cases:
            self.assertEqual(
                self.codec.validator.unknown_fields(
                    case["message"], case["type"], self.codec.messages
                ),
                case["unknownFields"],
            )
            control = deepcopy(case["message"])
            for path in case["unknownFields"]:
                control["managedOauth2"].pop(path.rsplit("/", 1)[-1])
            requests.extend(
                [
                    {"type": case["type"], "payload": case["message"]},
                    {"type": case["type"], "payload": control},
                ]
            )
        self.assertEqual(
            [result["kind"] for result in self.codec.validation_results(requests)],
            ["parse_error", "valid", "parse_error", "valid"],
        )

    def test_managed_oauth2_requires_presentation_and_complete_present_reference(self):
        message_type = PACKAGE + "ProviderAuthenticationSpecification"
        control = self.fixture("managed-oauth2-pinned-connection-bearer")
        self.codec.convert(message_type, json.dumps(control).encode(), "json", "bin")
        managed = self.codec.messages[PACKAGE + "ManagedOAuth2Authentication"]
        presentation = next(field for field in managed["field"] if field["name"] == "presentation")
        self.assertEqual(
            presentation["options"]["features"]["fieldPresence"], "LEGACY_REQUIRED"
        )
        removals = (
            ("presentation",),
            ("connectionRef", "connectionId"),
            ("connectionRef", "configurationDigest"),
            ("connectionRef", "connectorReleaseRef"),
            ("connectionRef", "resourceParent"),
            ("connectionRef", "connectorReleaseRef", "releaseId"),
            ("connectionRef", "connectorReleaseRef", "definitionDigest"),
            ("connectionRef", "connectorReleaseRef", "resourceParent"),
            ("connectionRef", "resourceParent", "projectId"),
        )
        invalid = []
        for path in removals:
            payload = deepcopy(control)
            location = payload["managedOauth2"]
            for field in path[:-1]:
                location = location[field]
            del location[path[-1]]
            invalid.append((path, payload))
        empty_reference = deepcopy(control)
        empty_reference["managedOauth2"]["connectionRef"] = {}
        invalid.append((("connectionRef",), empty_reference))
        for path, payload in invalid:
            with self.subTest(missing=path):
                result = subprocess.run(
                    [
                        self.codec.buf,
                        "convert",
                        str(self.codec.descriptor),
                        "--type",
                        message_type,
                        "--from=-#format=json",
                        "--to=-#format=bin",
                    ],
                    input=json.dumps(payload).encode(),
                    capture_output=True,
                    env=self.codec.env,
                )
                self.assertNotEqual(result.returncode, 0)

    def boundaries(self):
        anthropic = self.fixture("federation-anthropic-complete-target")["federation"]
        google = self.fixture("federation-google-complete-authored-audience-url")["federation"]
        google_setup = self.fixture("federation-google-public-setup-projection")
        anthropic_setup = self.fixture("federation-anthropic-inline-public-jwks-projection")
        legacy = self.fixture("management-entry-legacy-serving-and-new-desired-artifact")
        return (
            OneofBoundary(
                "CredentialPresentation",
                "presentation",
                True,
                {},
                {
                    "bearerToken": {},
                    "apiKeyHeader": {
                        "name": "cf-aig-authorization",
                        "placement": "PROVIDER_CREDENTIAL_PLACEMENT_HEADER",
                        "prefix": "Bearer",
                    },
                },
            ),
            OneofBoundary(
                "ProviderAuthenticationSpecification",
                "method",
                True,
                {},
                {
                    "subscription": {"presentation": {"bearerToken": {}}},
                    "passthrough": {"presentation": {"bearerToken": {}}},
                    "storedCredential": self.fixture("auth-stored-opaque-reference")[
                        "storedCredential"
                    ],
                    "noAuthentication": {},
                    "federation": anthropic,
                    "managedOauth2": self.fixture("managed-oauth2-pinned-connection-bearer")[
                        "managedOauth2"
                    ],
                },
            ),
            OneofBoundary(
                "ProviderEndpointSpecification",
                "endpoint",
                True,
                {},
                {
                    "network": {
                        "baseUrl": "https://api.example.invalid/v1/",
                        "pathConvention": "PROVIDER_ENDPOINT_PATH_CONVENTION_API_BASE",
                    },
                    "deployment": {"endpointId": "deployment-example"},
                },
            ),
            OneofBoundary(
                "ProviderFederationConfiguration",
                "target",
                True,
                {"issuerUrl": "https://issuer.example.invalid/issuer/"},
                {"anthropic": anthropic["anthropic"], "google": google["google"]},
            ),
            OneofBoundary(
                "ProviderPublicJwks",
                "source",
                True,
                {"keys": google_setup["publicKeys"]["keys"]},
                {
                    "inlineJwks": anthropic_setup["publicKeys"]["inlineJwks"],
                    "artifactRef": google_setup["publicKeys"]["artifactRef"],
                },
            ),
            OneofBoundary(
                "ProviderFederationPrincipal",
                "selector",
                True,
                {"roleIds": ["roles/aiplatform.user"]},
                {
                    "principalUri": self.fixture("federation-principal-specific-subject")[
                        "principalUri"
                    ],
                    "principalSetUri": google_setup["principal"]["principalSetUri"],
                },
            ),
            OneofBoundary(
                "ProviderDiscoveryMatch",
                "match",
                True,
                {},
                {
                    "wholeProvider": {},
                    "lab": {"lab": {"value": "anthropic"}},
                    "family": {"family": {"value": "claude-fable"}},
                    "modelIds": {"models": [{"value": "Namespace/Model:alias"}]},
                },
            ),
            OneofBoundary(
                "ProviderManagementEntry",
                "serving_state",
                False,
                {"connectionId": legacy["connectionId"]},
                {
                    "admittedConnection": legacy["admittedConnection"],
                    "managedService": {
                        "connectionId": legacy["connectionId"],
                        "includedModelCount": "0",
                        "billingRequiredModelCount": "0",
                    },
                },
            ),
        )

    def roundtrip_payload(self, message, payload):
        message_type = PACKAGE + message
        binary = self.codec.convert(
            message_type, json.dumps(payload).encode(), "json", "bin", validate=True
        )
        restored = self.codec.convert(message_type, binary, "bin", "json", validate=True)
        result = json.loads(restored)
        self.codec.assert_input_preserved(payload, result, message_type)
        self.assertEqual(
            binary,
            self.codec.convert(message_type, restored, "json", "bin", validate=True),
        )
        return result

    def assert_configurations(self, configurations, expected_count):
        configurations = enumerate(configurations)
        checked = 0
        while batch := list(islice(configurations, 128)):
            payload = {
                "presets": [
                    {"id": {"value": f"combination-{index}"}, "defaults": configuration}
                    for index, configuration in batch
                ]
            }
            with self.subTest(first=checked, size=len(batch)):
                self.roundtrip_payload("ProviderPresetCatalog", payload)
            checked += len(batch)
        self.assertEqual(checked, expected_count)

    def test_explicit_oneof_inventory_covers_every_current_arm(self):
        actual = {}
        for name, message in self.codec.messages.items():
            if not name.startswith(PACKAGE):
                continue
            for index, oneof in enumerate(message.get("oneofDecl", [])):
                actual[(name.removeprefix(PACKAGE), oneof["name"])] = {
                    field.get("jsonName", field["name"])
                    for field in message.get("field", [])
                    if field.get("oneofIndex") == index
                }
        expected = {
            (boundary.message, boundary.name): set(boundary.arms)
            for boundary in self.boundaries()
        }
        self.assertEqual(actual, expected)
        descriptor = json.loads(self.codec.descriptor.read_text())
        formats = next(
            enum
            for file in descriptor["file"]
            if file.get("package") == PACKAGE.rstrip(".")
            for enum in file.get("enumType", [])
            if enum["name"] == "ProviderApiFormat"
        )
        self.assertEqual(
            {value["name"] for value in formats["value"] if value["number"] != 0},
            set(API_FORMATS),
        )

    def test_every_oneof_arm_preserves_its_values_independently(self):
        for boundary in self.boundaries():
            for arm, value in boundary.arms.items():
                with self.subTest(message=boundary.message, arm=arm):
                    restored = self.roundtrip_payload(
                        boundary.message, boundary.common | {arm: value}
                    )
                    self.assertEqual(set(restored) & boundary.arms.keys(), {arm})

    def test_every_exclusive_json_pair_rejects_both_input_orders_before_validation(self):
        checked = 0
        for boundary in self.boundaries():
            message_type = PACKAGE + boundary.message
            descriptor = self.codec.messages[message_type]
            group = next(
                index
                for index, oneof in enumerate(descriptor["oneofDecl"])
                if oneof["name"] == boundary.name
            )
            memberships = {
                field.get("jsonName", field["name"]): field["oneofIndex"]
                for field in descriptor.get("field", [])
                if "oneofIndex" in field
            }
            self.assertEqual({memberships[arm] for arm in boundary.arms}, {group})
            for arm, value in boundary.arms.items():
                self.codec.convert(
                    message_type,
                    json.dumps(boundary.common | {arm: value}).encode(),
                    "json",
                    "bin",
                    validate=False,
                )
            for first, second in permutations(boundary.arms, 2):
                with self.subTest(message=boundary.message, first=first, second=second):
                    payload = boundary.common | {
                        first: boundary.arms[first],
                        second: boundary.arms[second],
                    }
                    result = subprocess.run(
                        [
                            self.codec.buf,
                            "convert",
                            str(self.codec.descriptor),
                            "--type",
                            message_type,
                            "--from=-#format=json",
                            "--to=-#format=bin",
                        ],
                        input=json.dumps(payload).encode(),
                        capture_output=True,
                        env=self.codec.env,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    checked += 1
        self.assertEqual(checked, 54)

    def test_empty_required_choices_reject_but_serving_state_may_be_unset(self):
        required = []
        for boundary in self.boundaries():
            with self.subTest(message=boundary.message):
                if not boundary.required:
                    self.roundtrip_payload(boundary.message, boundary.common)
                    continue
                self.codec.convert(
                    PACKAGE + boundary.message,
                    json.dumps(boundary.common).encode(),
                    "json",
                    "bin",
                    validate=False,
                )
                required.append(boundary)
        results = self.codec.validation_results(
            [
                {"type": PACKAGE + boundary.message, "payload": boundary.common}
                for boundary in required
            ]
        )
        for boundary, result in zip(required, results, strict=True):
            with self.subTest(message=boundary.message):
                self.assertEqual(result["kind"], "invalid", result)
                self.assertEqual(
                    [
                        (violation["ruleId"], violation["fieldPath"])
                        for violation in result["violations"]
                    ],
                    [("required", [{"fieldName": boundary.name}])],
                )

    def test_binary_oneofs_follow_standard_last_arm_wins_semantics(self):
        for boundary in self.boundaries():
            first, second = islice(boundary.arms, 2)
            encoded = {
                arm: self.codec.convert(
                    PACKAGE + boundary.message,
                    json.dumps(boundary.common | {arm: boundary.arms[arm]}).encode(),
                    "json",
                    "bin",
                    validate=True,
                )
                for arm in (first, second)
            }
            for earlier, later in ((first, second), (second, first)):
                with self.subTest(message=boundary.message, earlier=earlier, later=later):
                    merged = self.codec.convert(
                        PACKAGE + boundary.message,
                        encoded[earlier] + encoded[later],
                        "bin",
                        "json",
                    )
                    self.assertEqual(set(json.loads(merged)) & boundary.arms.keys(), {later})

    def test_exhaustive_canonical_independent_settings_product(self):
        auth = next(
            boundary.arms
            for boundary in self.boundaries()
            if boundary.message == "ProviderAuthenticationSpecification"
        )
        endpoints = next(
            boundary.arms
            for boundary in self.boundaries()
            if boundary.message == "ProviderEndpointSpecification"
        )
        listed = (None, {}, {"models": [{"value": "Namespace/Model:alias"}]})
        discovery = (None,) + tuple(
            {"mode": "PROVIDER_DISCOVERY_MODE_" + mode}
            for mode in ("OFF", "ALL", "SELECTED")
        )
        defaults = (None, {}, {"formats": list(API_FORMATS[:2])})
        overrides = (
            [],
            self.fixture("model-overrides-first-match-and-explicit-empty-replacement")[
                "modelOverrides"
            ],
        )

        def configurations():
            for method, endpoint, models, discover, formats, rules, output in product(
                auth.items(), endpoints.items(), listed, discovery, defaults, overrides, OUTPUT_LIMITS
            ):
                selection = {}
                if models is not None:
                    selection["listedModels"] = models
                if discover is not None:
                    selection["discovery"] = discover
                compatibility = dict(output)
                if formats is not None:
                    compatibility["defaultFormats"] = formats
                if rules:
                    compatibility["modelOverrides"] = rules
                yield {
                    "contractVersion": "1",
                    "authentication": dict([method]),
                    "endpoint": dict([endpoint]),
                    "modelSelection": selection,
                    "compatibility": compatibility,
                    "profile": {"displayName": "", "description": ""},
                    "routingPolicy": {
                        "preference": 0,
                        "eligibility": "PROVIDER_ROUTING_ELIGIBILITY_ENABLED",
                    },
                }

        self.assert_configurations(configurations(), 3456)

    def test_every_api_format_subset_coexists_with_each_output_limit_choice(self):
        def configurations():
            for size in range(len(API_FORMATS) + 1):
                for formats in combinations(API_FORMATS, size):
                    for output in OUTPUT_LIMITS:
                        yield {
                            "contractVersion": "1",
                            "compatibility": {
                                "defaultFormats": {"formats": list(formats)},
                                **output,
                            },
                        }

        self.assert_configurations(configurations(), 4096)

    def test_routing_profile_and_pricing_reference_settings_are_independent(self):
        def configurations():
            for preference, eligibility, profile, pricing in product(
                (-7, 0, 7),
                ("ENABLED", "DISABLED"),
                (None, {}, {"displayName": "", "description": ""}),
                (None, {}, {"source": {"value": "reference-catalog"}}),
            ):
                configuration = {
                    "contractVersion": "1",
                    "routingPolicy": {
                        "preference": preference,
                        "eligibility": "PROVIDER_ROUTING_ELIGIBILITY_" + eligibility,
                    },
                }
                if profile is not None:
                    configuration["profile"] = profile
                if pricing is not None:
                    configuration["pricingBasis"] = pricing
                yield configuration

        self.assert_configurations(configurations(), 54)

    def test_both_authored_override_orders_preserve_empty_replacement_and_defaults(self):
        compatibility = self.fixture("model-overrides-first-match-and-explicit-empty-replacement")
        authored = compatibility["modelOverrides"]
        first = self.roundtrip_payload("ProviderCompatibilityConfiguration", compatibility)
        compatibility["modelOverrides"] = list(reversed(authored))
        second = self.roundtrip_payload("ProviderCompatibilityConfiguration", compatibility)
        self.assertEqual(second["modelOverrides"], list(reversed(first["modelOverrides"])))
        self.assertNotEqual(first["modelOverrides"], second["modelOverrides"])
        self.assertEqual(first["defaultFormats"], second["defaultFormats"])

    def test_public_setup_sources_selectors_and_publication_are_independent(self):
        boundaries = {boundary.message: boundary for boundary in self.boundaries()}
        sources = boundaries["ProviderPublicJwks"].arms
        selectors = boundaries["ProviderFederationPrincipal"].arms
        setup = self.fixture("federation-google-public-setup-projection")
        for source, selector, publication in product(
            sources.items(),
            selectors.items(),
            (
                "PROVIDER_JWKS_PUBLICATION_INLINE_TO_PROVIDER",
                "PROVIDER_JWKS_PUBLICATION_UPLOAD_TO_PROVIDER",
            ),
        ):
            with self.subTest(source=source[0], selector=selector[0], publication=publication):
                setup["publicKeys"] = dict([source])
                setup["principal"] = dict([selector]) | {"roleIds": ["roles/aiplatform.user"]}
                setup["keyPublication"] = publication
                self.roundtrip_payload("ProviderFederationSetup", setup)

    def test_serving_state_does_not_exclude_desired_configuration_or_observations(self):
        entry = self.fixture("management-entry-legacy-serving-and-new-desired-artifact")
        entry.pop("admittedConnection")
        entry["federationSetup"] = self.fixture("federation-google-public-setup-projection")
        serving = next(
            boundary.arms
            for boundary in self.boundaries()
            if boundary.message == "ProviderManagementEntry"
        )
        for state in ({},) + tuple({arm: value} for arm, value in serving.items()):
            with self.subTest(serving=tuple(state)):
                self.roundtrip_payload("ProviderManagementEntry", entry | state)

    def test_conditional_drafts_retain_blank_inputs_without_implying_admission(self):
        drafts = (
            ("ProviderConfigurationSpecification", {"contractVersion": "1"}),
            (
                "ProviderConfigurationSpecification",
                {
                    "contractVersion": "1",
                    "endpoint": {"network": {"baseUrl": ""}},
                    "authentication": {"storedCredential": {"presentation": {"bearerToken": {}}}},
                    "modelSelection": {
                        "listedModels": {},
                        "discovery": {"mode": "PROVIDER_DISCOVERY_MODE_SELECTED"},
                    },
                    "compatibility": {
                        "defaultFormats": {},
                        "modelOverrides": [{"match": {"pattern": ""}, "replacementFormats": {}}],
                    },
                },
            ),
            ("ProviderEndpointSpecification", {"deployment": {"endpointId": ""}}),
            ("ProviderAuthenticationSpecification", {"subscription": {}}),
            ("ProviderAuthenticationSpecification", {"passthrough": {}}),
            ("ProviderFederationConfiguration", {"issuerUrl": "", "anthropic": {}}),
            ("ProviderFederationConfiguration", {"issuerUrl": "", "google": {"projectId": ""}}),
            ("ProviderDiscoveryMatch", {"lab": {}}),
            ("ProviderDiscoveryMatch", {"family": {}}),
            ("ProviderDiscoveryMatch", {"modelIds": {}}),
        )
        for message, payload in drafts:
            with self.subTest(message=message, payload=payload):
                self.roundtrip_payload(message, payload)

    def test_explicit_false_and_zero_observations_remain_distinct_from_absence(self):
        for models, truncated in product(
            (None, {}, {"models": [{"value": "Namespace/Model:alias"}]}),
            (None, False, True),
        ):
            payload = {}
            if models is not None:
                payload["matches"] = models
            if truncated is not None:
                payload["truncated"] = truncated
            with self.subTest(models=models, truncated=truncated):
                restored = self.roundtrip_payload("ProviderModelGlobLookupResult", payload)
                if truncated is None:
                    self.assertNotIn("truncated", restored)
                else:
                    self.assertIn("truncated", restored)
                    self.assertIs(restored["truncated"], truncated)
        counter_names = ("discovered", "matched", "eligible", "heldForPricing", "excluded")
        for matched, counts in product(
            (None, False, True),
            (
                None,
                {},
                dict.fromkeys(counter_names, "0"),
                dict(zip(counter_names, ("13", "11", "5", "4", "2"))),
            ),
        ):
            payload = {
                "state": "PROVIDER_DISCOVERY_PREVIEW_STATE_READY",
                "models": [{"model": {"identifier": {"value": "Namespace/Model:alias"}}}],
            }
            if matched is not None:
                payload["models"][0]["matched"] = matched
            if counts is not None:
                payload["counts"] = counts
            with self.subTest(matched=matched, counts=counts):
                restored = self.roundtrip_payload("ProviderDiscoveryPreview", payload)
                model = restored["models"][0]
                if matched is None:
                    self.assertNotIn("matched", model)
                else:
                    self.assertIn("matched", model)
                    self.assertIs(model["matched"], matched)
                if counts is None:
                    self.assertNotIn("counts", restored)
                else:
                    self.assertIn("counts", restored)
                    self.assertEqual(restored["counts"], counts)


if __name__ == "__main__":
    unittest.main()
