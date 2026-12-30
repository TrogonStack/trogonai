package main

import (
	"slices"
	"testing"
)

func TestLifecyclePathsAcceptAuthorizationAttemptShape(t *testing.T) {
	graph := authorizationAttemptGraph()
	if problems := validateLifecyclePaths(graph); len(problems) != 0 {
		t.Fatalf("valid lifecycle rejected: %v", problems)
	}
}

func TestLifecyclePathsRejectBudgetOverflow(t *testing.T) {
	graph := authorizationAttemptGraph()
	graph.budget = 1_529
	problems := validateLifecyclePaths(graph)
	if !slices.Contains(problems, "longest timer path is 1800s, exceeding budget 1529s") {
		t.Fatalf("budget failure missing from %v", problems)
	}
}

func TestLifecyclePathsUseMaximumTimeoutForBudget(t *testing.T) {
	graph := authorizationAttemptGraph()
	graph.budget = 1_799
	problems := validateLifecyclePaths(graph)
	if !slices.Contains(problems, "longest timer path is 1800s, exceeding budget 1799s") {
		t.Fatalf("maximum timeout budget failure missing from %v", problems)
	}
}

func TestLifecyclePathsRejectCycle(t *testing.T) {
	graph := authorizationAttemptGraph()
	graph.transitions = append(graph.transitions, lifecycleTransition{from: "OutcomeUnknown", event: "retry", to: "Exchanging"})
	problems := validateLifecyclePaths(graph)
	if !slices.Contains(problems, "lifecycle graph contains a cycle other than an explicit self-loop") {
		t.Fatalf("cycle failure missing from %v", problems)
	}
}

func authorizationAttemptGraph() lifecycleGraph {
	return lifecycleGraph{
		states: map[string]bool{
			"AwaitingConsent": false,
			"CallbackClaimed": false,
			"Exchanging":      false,
			"OutcomeUnknown":  false,
			"Completed":       true,
			"Failed":          true,
			"Cancelled":       true,
			"Expired":         true,
		},
		initialState: "AwaitingConsent",
		budget:       1_800,
		transitions: []lifecycleTransition{
			{from: "AwaitingConsent", to: "CallbackClaimed"},
			{from: "AwaitingConsent", to: "Failed"},
			{from: "AwaitingConsent", to: "Cancelled"},
			{from: "AwaitingConsent", to: "Expired"},
			{from: "CallbackClaimed", to: "Exchanging"},
			{from: "CallbackClaimed", to: "Failed"},
			{from: "CallbackClaimed", to: "Cancelled"},
			{from: "CallbackClaimed", to: "Expired"},
			{from: "Exchanging", to: "Completed"},
			{from: "Exchanging", to: "Failed"},
			{from: "Exchanging", to: "OutcomeUnknown"},
			{from: "OutcomeUnknown", to: "Completed"},
			{from: "OutcomeUnknown", to: "Failed"},
		},
		timers: []lifecycleTimer{
			{name: "consent", within: 600, maximumWithin: 600, timeoutKey: "consent", covers: []string{"AwaitingConsent", "CallbackClaimed"}},
			{name: "exchange", within: 30, maximumWithin: 300, timeoutKey: "exchange", covers: []string{"Exchanging"}},
			{name: "reconcile", within: 900, maximumWithin: 900, timeoutKey: "reconcile", covers: []string{"OutcomeUnknown"}},
		},
	}
}
