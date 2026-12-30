package main

import (
	"context"
	"strings"
	"unicode"

	"buf.build/go/bufplugin/check"
	"buf.build/go/bufplugin/check/checkutil"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/reflect/protoregistry"
	"google.golang.org/protobuf/types/dynamicpb"
)

func checkNATSSubjects(ctx context.Context, out check.ResponseWriter, req check.Request) error {
	// Use the module's pinned options, including releases without routing fields.
	var files protoregistry.Files
	for _, file := range req.FileDescriptors() {
		fd := file.ProtoreflectFileDescriptor()
		if fd.Package() == "trogon.nats.micro.v1alpha1" {
			if err := files.RegisterFile(fd); err != nil {
				return err
			}
		}
	}
	if files.NumFiles() == 0 {
		return nil
	}
	types := dynamicpb.NewTypes(&files)
	validate := func(d protoreflect.Descriptor) error {
		problem, err := natsSubjectViolation(types, d.Options())
		if problem != "" {
			out.AddAnnotation(check.WithDescriptor(d), check.WithMessagef("%s: %s.", d.FullName(), problem))
		}
		return err
	}
	checkService := func(_ context.Context, _ check.ResponseWriter, _ check.Request, service protoreflect.ServiceDescriptor) error {
		if err := validate(service); err != nil {
			return err
		}
		for i := range service.Methods().Len() {
			if err := validate(service.Methods().Get(i)); err != nil {
				return err
			}
		}
		return nil
	}
	return checkutil.NewServiceRuleHandler(checkService, checkutil.WithoutImports()).Handle(ctx, out, req)
}

func natsSubjectViolation(types *dynamicpb.Types, options proto.Message) (string, error) {
	// Decode extensions with the imported schema even when Go lacks generated bindings.
	raw, err := proto.Marshal(options)
	if err != nil || len(raw) == 0 {
		return "", err
	}
	decoded := options.ProtoReflect().New()
	if err := (proto.UnmarshalOptions{Resolver: types}).Unmarshal(raw, decoded.Interface()); err != nil {
		return "", err
	}
	var problem string
	decoded.Range(func(ext protoreflect.FieldDescriptor, value protoreflect.Value) bool {
		switch ext.FullName() {
		case "trogon.nats.micro.v1alpha1.service":
			problem = checkSubjectList(value.Message(), "subject_layouts")
		case "trogon.nats.micro.v1alpha1.method":
			problem = checkSubjectList(value.Message(), "endpoint_subjects")
		}
		return problem == ""
	})
	return problem, nil
}

func checkSubjectList(options protoreflect.Message, name protoreflect.Name) string {
	field := options.Descriptor().Fields().ByName(name)
	if field == nil || !options.Has(field) {
		return ""
	}
	list := options.Get(field).List()
	for i := range list.Len() {
		value := list.Get(i)
		switch name {
		case "subject_layouts":
			if field.Enum().Values().ByNumber(value.Enum()) == nil {
				return "subject_layouts contains an unknown layout"
			}
		case "endpoint_subjects":
			if problem := checkLiteralSubject(value.String()); problem != "" {
				return problem
			}
		}
	}
	return ""
}

func checkLiteralSubject(subject string) string {
	if subject == "" {
		return "endpoint_subjects contains an empty subject"
	}
	// Match the published-subject limits in trogon-nats and connect-nats.
	tokens := strings.Count(subject, ".") + 1
	if tokens < 2 || tokens > 16 || len(subject) > 256 {
		return "endpoint_subjects requires 2 to 16 tokens and at most 256 bytes per subject"
	}
	if strings.HasPrefix(subject, ".") || strings.HasSuffix(subject, ".") || strings.Contains(subject, "..") ||
		strings.ContainsFunc(subject, func(r rune) bool {
			return r == '*' || r == '>' || unicode.IsSpace(r) || unicode.IsControl(r)
		}) {
		return "endpoint_subjects contains an invalid literal subject"
	}
	return ""
}
