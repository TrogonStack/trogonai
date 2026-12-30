package main

import (
	"strings"
	"testing"

	"google.golang.org/protobuf/encoding/prototext"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoregistry"
	"google.golang.org/protobuf/types/descriptorpb"
	"google.golang.org/protobuf/types/dynamicpb"
)

func TestNATSSubjectOptions(t *testing.T) {
	const limit = "endpoint_subjects requires 2 to 16 tokens and at most 256 bytes per subject"
	const schema = `
		name: "options.proto" package: "trogon.nats.micro.v1alpha1" syntax: "proto3"
		dependency: "google/protobuf/descriptor.proto"
		enum_type: { name: "Layout"
			value: { name: "UNSPECIFIED" number: 0 }
			value: { name: "PREFIX_SERVICE_METHOD" number: 1 }
			value: { name: "PACKAGE_METHOD" number: 2 }
		}
		message_type: { name: "ServiceOptions"
			field: { name: "subject_layouts" number: 7 label: LABEL_REPEATED type: TYPE_ENUM type_name: "Layout" }
		}
		message_type: { name: "MethodOptions"
			field: { name: "endpoint_subjects" number: 2 label: LABEL_REPEATED type: TYPE_STRING }
		}
		extension: { name: "service" number: 870014 extendee: ".google.protobuf.ServiceOptions" type: TYPE_MESSAGE type_name: "ServiceOptions" }
		extension: { name: "method" number: 870015 extendee: ".google.protobuf.MethodOptions" type: TYPE_MESSAGE type_name: "MethodOptions" }
	`
	file := &descriptorpb.FileDescriptorProto{}
	if err := prototext.Unmarshal([]byte(schema), file); err != nil {
		t.Fatal(err)
	}
	fd, err := protodesc.NewFile(file, protoregistry.GlobalFiles)
	if err != nil {
		t.Fatal(err)
	}
	var files protoregistry.Files
	if err := files.RegisterFile(fd); err != nil {
		t.Fatal(err)
	}
	types := dynamicpb.NewTypes(&files)
	for _, tc := range []struct{ option, value, want string }{
		{"service", "", ""},
		{"service", "subject_layouts: [UNSPECIFIED]", ""},
		{"service", "subject_layouts: [PACKAGE_METHOD]", ""},
		{"service", "subject_layouts: [PREFIX_SERVICE_METHOD, PACKAGE_METHOD]", ""},
		{"service", "subject_layouts: [PACKAGE_METHOD, UNSPECIFIED, PACKAGE_METHOD]", ""},
		{"service", "subject_layouts: [42]", "subject_layouts contains an unknown layout"},
		{"service", "subject_layouts: [PACKAGE_METHOD, 42]", "subject_layouts contains an unknown layout"},
		{"method", "", ""},
		{"method", `endpoint_subjects: ["x.get"]`, ""},
		{"method", `endpoint_subjects: ["x.get", "y.get", "x.get"]`, ""},
		{"method", `endpoint_subjects: ["x.get", "flat"]`, limit},
		{"method", `endpoint_subjects: ["x.get", "` + strings.Repeat("x.", 15) + `get"]`, ""},
		{"method", `endpoint_subjects: ["x.get", "` + strings.Repeat("x.", 16) + `get"]`, limit},
		{"method", `endpoint_subjects: ["x.get", "y.` + strings.Repeat("é", 127) + `"]`, ""},
		{"method", `endpoint_subjects: ["x.get", "y.` + strings.Repeat("é", 128) + `"]`, limit},
		{"method", `endpoint_subjects: [""]`, "endpoint_subjects contains an empty subject"},
		{"method", `endpoint_subjects: ["x.get", ""]`, "endpoint_subjects contains an empty subject"},
		{"method", `endpoint_subjects: ["x.get", "y.*"]`, "endpoint_subjects contains an invalid literal subject"},
		{"method", `endpoint_subjects: ["x.get", "y.g>et"]`, "endpoint_subjects contains an invalid literal subject"},
		{"method", `endpoint_subjects: ["x.get", ".y"]`, "endpoint_subjects contains an invalid literal subject"},
		{"method", `endpoint_subjects: ["x.get", "y."]`, "endpoint_subjects contains an invalid literal subject"},
		{"method", `endpoint_subjects: ["x.get", "y..get"]`, "endpoint_subjects contains an invalid literal subject"},
		{"method", `endpoint_subjects: ["x.get", "y.get now"]`, "endpoint_subjects contains an invalid literal subject"},
		{"method", `endpoint_subjects: ["x.get", "y.\000get"]`, "endpoint_subjects contains an invalid literal subject"},
	} {
		var opts proto.Message = &descriptorpb.ServiceOptions{}
		if tc.option == "method" {
			opts = &descriptorpb.MethodOptions{}
		}
		text := "[trogon.nats.micro.v1alpha1." + tc.option + "] { " + tc.value + " }"
		if err := (prototext.UnmarshalOptions{Resolver: types}).Unmarshal([]byte(text), opts); err != nil {
			t.Fatal(err)
		}
		raw, err := proto.Marshal(opts)
		if err != nil {
			t.Fatal(err)
		}
		if err := proto.Unmarshal(raw, opts); err != nil {
			t.Fatal(err)
		}
		got, err := natsSubjectViolation(types, opts)
		if err != nil || got != tc.want {
			t.Errorf("%s: got %q, %v, want %q", text, got, err, tc.want)
		}
	}
}
