package main

import (
	"context"
	"regexp"

	"buf.build/go/bufplugin/check"
	"buf.build/go/bufplugin/descriptor"
	"google.golang.org/protobuf/reflect/protoreflect"
)

var alphaVersion = regexp.MustCompile("^v[0-9]+alpha[0-9]+$")

func checkNewMessages(_ context.Context, out check.ResponseWriter, req check.Request) error {
	for _, message := range newNonAlphaMessages(req.AgainstFileDescriptors(), req.FileDescriptors()) {
		out.AddAnnotation(check.WithDescriptor(message), check.WithMessagef(
			"New message %s must use an alpha package version such as v1alpha1.", message.FullName()))
	}
	return nil
}

func newNonAlphaMessages(base, head []descriptor.FileDescriptor) []protoreflect.MessageDescriptor {
	existing := make(map[protoreflect.FullName]bool)
	visitMessages(base, func(m protoreflect.MessageDescriptor) { existing[m.FullName()] = true })
	var additions []protoreflect.MessageDescriptor
	visitMessages(head, func(m protoreflect.MessageDescriptor) {
		if !existing[m.FullName()] {
			additions = append(additions, m)
		}
	})
	return additions
}

func visitMessages(files []descriptor.FileDescriptor, visit func(protoreflect.MessageDescriptor)) {
	var walk func(protoreflect.MessageDescriptors)
	walk = func(messages protoreflect.MessageDescriptors) {
		for i := range messages.Len() {
			message := messages.Get(i)
			if !message.IsMapEntry() {
				visit(message)
				walk(message.Messages())
			}
		}
	}
	for _, file := range files {
		if file.IsImport() {
			continue
		}
		fd := file.ProtoreflectFileDescriptor()
		if !alphaVersion.MatchString(string(fd.Package().Name())) {
			walk(fd.Messages())
		}
	}
}
