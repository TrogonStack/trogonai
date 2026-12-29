package main

import (
	"context"
	"strings"

	"buf.build/go/bufplugin/check"
	"buf.build/go/bufplugin/check/checkutil"
	"google.golang.org/genproto/googleapis/api/annotations"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
)

func main() {
	check.Main(&check.Spec{Rules: []*check.RuleSpec{
		{
			ID:      "HTTP_PATH_PACKAGE_VERSION",
			Purpose: "Require HTTP paths to start with the protobuf package version.",
			Type:    check.RuleTypeLint,
			Handler: checkutil.NewMethodRuleHandler(checkHTTPVersion, checkutil.WithoutImports()),
		},
		{
			ID:      "NATS_RPC_SINGLE_SUBJECT",
			Purpose: "Allow at most one NATS subject layout per service and one override per RPC.",
			Type:    check.RuleTypeLint,
			Handler: check.RuleHandlerFunc(checkNATSSubjects),
		},
		{
			ID:      "NEW_MESSAGE_REQUIRES_ALPHA",
			Purpose: "Require new messages to use a numbered alpha package version.",
			Type:    check.RuleTypeBreaking,
			Handler: check.RuleHandlerFunc(checkNewMessages),
		},
		{
			ID:      "BOUNDED_PROCESS_LIFECYCLE",
			Purpose: "Require lifecycle options to describe a reachable, terminal, bounded process graph.",
			Type:    check.RuleTypeLint,
			Handler: check.RuleHandlerFunc(checkLifecycles),
		},
	}})
}

func checkHTTPVersion(_ context.Context, out check.ResponseWriter, _ check.Request, method protoreflect.MethodDescriptor) error {
	opts := method.Options()
	if !proto.HasExtension(opts, annotations.E_Http) {
		return nil
	}
	rule := proto.GetExtension(opts, annotations.E_Http).(*annotations.HttpRule)
	version := string(method.ParentFile().Package().Name())
	checkBindings(rule, version, func(path string) {
		out.AddAnnotation(check.WithDescriptor(method), check.WithMessagef(
			"HTTP path %q on %s must start with /%s to match the package version.", path, method.Name(), version))
	})
	return nil
}

func checkBindings(rule *annotations.HttpRule, version string, report func(string)) {
	path := bindingPath(rule)
	prefix := "/" + version
	if path != prefix && !strings.HasPrefix(path, prefix+"/") {
		report(path)
	}
	for _, binding := range rule.GetAdditionalBindings() {
		checkBindings(binding, version, report)
	}
}

func bindingPath(rule *annotations.HttpRule) string {
	switch pattern := rule.GetPattern().(type) {
	case *annotations.HttpRule_Get:
		return pattern.Get
	case *annotations.HttpRule_Put:
		return pattern.Put
	case *annotations.HttpRule_Post:
		return pattern.Post
	case *annotations.HttpRule_Delete:
		return pattern.Delete
	case *annotations.HttpRule_Patch:
		return pattern.Patch
	case *annotations.HttpRule_Custom:
		return pattern.Custom.GetPath()
	default:
		return ""
	}
}
