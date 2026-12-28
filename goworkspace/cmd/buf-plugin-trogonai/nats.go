package main

import (
	"context"
	"fmt"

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
	if list.Len() > 1 {
		return fmt.Sprintf("%s accepts at most one value", name)
	}
	if name == "endpoint_subjects" && list.Get(0).String() == "" {
		return "endpoint_subjects contains an empty subject"
	}
	if name == "subject_layouts" && field.Enum().Values().ByNumber(list.Get(0).Enum()) == nil {
		return "subject_layouts contains an unknown layout"
	}
	return ""
}
