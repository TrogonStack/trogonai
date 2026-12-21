package main

import (
	"slices"
	"testing"

	"buf.build/go/bufplugin/descriptor"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/types/descriptorpb"
)

type testFile struct {
	descriptor.FileDescriptor
	file     protoreflect.FileDescriptor
	imported bool
}

func (f testFile) IsImport() bool                                          { return f.imported }
func (f testFile) ProtoreflectFileDescriptor() protoreflect.FileDescriptor { return f.file }

func schema(t *testing.T, name, pkg string, messages ...*descriptorpb.DescriptorProto) testFile {
	t.Helper()
	fd, err := protodesc.NewFile(&descriptorpb.FileDescriptorProto{
		Syntax: proto.String("proto3"), Name: proto.String(name), Package: proto.String(pkg), MessageType: messages,
	}, nil)
	if err != nil {
		t.Fatal(err)
	}
	return testFile{file: fd}
}

func message(name string, nested ...*descriptorpb.DescriptorProto) *descriptorpb.DescriptorProto {
	return &descriptorpb.DescriptorProto{Name: proto.String(name), NestedType: nested}
}

func TestNewMessagePackage(t *testing.T) {
	for _, tc := range []struct {
		pkg    string
		exempt bool
	}{
		{"api.v1alpha1", true}, {"api.v22alpha12", true}, {"api.v1beta1", false}, {"api.v2", false},
		{"api.v1alpha1.extra", false}, {"api.v1alpha", false}, {"api", false}, {"", false},
	} {
		file := schema(t, "new.proto", tc.pkg, message("New"))
		if got := newNonAlphaMessages(nil, []descriptor.FileDescriptor{file}); (len(got) == 0) != tc.exempt {
			t.Errorf("package %q: got %d violations, want exempt=%t", tc.pkg, len(got), tc.exempt)
		}
	}
}

func TestNewMessageIdentity(t *testing.T) {
	imported := schema(t, "import.proto", "api.v1", message("External"))
	imported.imported = true
	base := []descriptor.FileDescriptor{
		schema(t, "old.proto", "api.v1", message("Event"), message("Gone")),
		schema(t, "alpha.proto", "api.v1alpha1", message("Promoted")),
		imported,
	}
	tags := message("TagsEntry")
	tags.Options = &descriptorpb.MessageOptions{MapEntry: proto.Bool(true)}
	for i, name := range []string{"key", "value"} {
		tags.Field = append(tags.Field, &descriptorpb.FieldDescriptorProto{
			Name: proto.String(name), Number: proto.Int32(int32(i + 1)), Type: descriptorpb.FieldDescriptorProto_TYPE_STRING.Enum(),
		})
	}
	event := message("Event", tags, message("Detail", message("Value")))
	event.Field = []*descriptorpb.FieldDescriptorProto{{
		Name: proto.String("tags"), Number: proto.Int32(1), Label: descriptorpb.FieldDescriptorProto_LABEL_REPEATED.Enum(),
		Type: descriptorpb.FieldDescriptorProto_TYPE_MESSAGE.Enum(), TypeName: proto.String(".api.v1.Event.TagsEntry"),
	}}
	dep := schema(t, "dep.proto", "dep.v1", message("Ignored"))
	dep.imported = true
	head := []descriptor.FileDescriptor{
		schema(t, "moved.proto", "api.v1", event, message("Promoted"), message("External")),
		dep,
	}
	var got []string
	for _, m := range newNonAlphaMessages(base, head) {
		got = append(got, string(m.FullName()))
	}
	want := []string{"api.v1.Event.Detail", "api.v1.Event.Detail.Value", "api.v1.Promoted", "api.v1.External"}
	if !slices.Equal(got, want) {
		t.Errorf("got %v, want %v", got, want)
	}
}
