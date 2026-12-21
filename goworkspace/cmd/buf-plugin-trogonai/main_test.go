package main

import (
	"slices"
	"testing"

	"google.golang.org/genproto/googleapis/api/annotations"
)

func TestHTTPPackageVersion(t *testing.T) {
	for _, test := range []struct {
		version string
		rule    *annotations.HttpRule
		want    []string
	}{
		{"v1alpha1", &annotations.HttpRule{Pattern: &annotations.HttpRule_Post{Post: "/v1alpha1/boards"}}, nil},
		{"v1alpha1", &annotations.HttpRule{Pattern: &annotations.HttpRule_Get{Get: "/v1/boards"}}, []string{"/v1/boards"}},
		{"v1", &annotations.HttpRule{Pattern: &annotations.HttpRule_Delete{Delete: "/v10/items"}}, []string{"/v10/items"}},
		{"v2", &annotations.HttpRule{Pattern: &annotations.HttpRule_Put{Put: "/items/v2"}}, []string{"/items/v2"}},
		{"v2", &annotations.HttpRule{
			Pattern: &annotations.HttpRule_Patch{Patch: "/v2/items/{id}"},
			AdditionalBindings: []*annotations.HttpRule{
				{Pattern: &annotations.HttpRule_Patch{Patch: "/v2/items"}},
				{Pattern: &annotations.HttpRule_Custom{Custom: &annotations.CustomHttpPattern{Kind: "HEAD", Path: "/v1/items"}}},
				{Pattern: &annotations.HttpRule_Post{Post: "/items"}},
			},
		}, []string{"/v1/items", "/items"}},
	} {
		var got []string
		checkBindings(test.rule, test.version, func(path string) { got = append(got, path) })
		if !slices.Equal(got, test.want) {
			t.Errorf("%s %v: invalid paths %q, want %q", test.version, test.rule, got, test.want)
		}
	}
}
