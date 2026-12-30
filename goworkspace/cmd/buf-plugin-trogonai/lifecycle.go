package main

import (
	"context"
	"fmt"
	"slices"

	"buf.build/go/bufplugin/check"
	"buf.build/go/bufplugin/descriptor"
	"google.golang.org/protobuf/encoding/protowire"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/types/dynamicpb"
)

const lifecycleExtensionName = "trogon.process.v1alpha1.lifecycle"

func checkLifecycles(_ context.Context, out check.ResponseWriter, req check.Request) error {
	ext := findLifecycleExtension(req.FileDescriptors())
	if ext == nil {
		return nil
	}
	for _, file := range req.FileDescriptors() {
		if file.IsImport() {
			continue
		}
		walkMessages(file.ProtoreflectFileDescriptor().Messages(), func(message protoreflect.MessageDescriptor) {
			options := message.Options()
			lifecycle, present := lifecycleOption(options, ext)
			if !present {
				return
			}
			if lifecycle == nil {
				out.AddAnnotation(check.WithDescriptor(message), check.WithMessagef("lifecycle option has an invalid value"))
				return
			}
			for _, problem := range validateLifecycle(lifecycle, message, req.FileDescriptors()) {
				out.AddAnnotation(check.WithDescriptor(message), check.WithMessagef("%s: %s", message.FullName(), problem))
			}
		})
	}
	return nil
}

func lifecycleOption(options protoreflect.ProtoMessage, extension protoreflect.ExtensionType) (protoreflect.Message, bool) {
	descriptor := extension.TypeDescriptor().Descriptor()
	unknown := options.ProtoReflect().GetUnknown()
	for len(unknown) > 0 {
		number, kind, consumed := protowire.ConsumeTag(unknown)
		if consumed < 0 {
			return nil, false
		}
		unknown = unknown[consumed:]
		if number == descriptor.Number() && kind == protowire.BytesType {
			payload, size := protowire.ConsumeBytes(unknown)
			if size < 0 {
				return nil, true
			}
			message := dynamicpb.NewMessage(descriptor.Message())
			if err := proto.Unmarshal(payload, message); err != nil {
				return nil, true
			}
			return message, true
		}
		size := protowire.ConsumeFieldValue(number, kind, unknown)
		if size < 0 {
			return nil, false
		}
		unknown = unknown[size:]
	}
	return nil, false
}

func findLifecycleExtension(files []descriptor.FileDescriptor) protoreflect.ExtensionType {
	for _, file := range files {
		if extension := findLifecycleExtensionInFile(file.ProtoreflectFileDescriptor(), map[protoreflect.FullName]bool{}); extension != nil {
			return dynamicpb.NewExtensionType(extension)
		}
	}
	return nil
}

func findLifecycleExtensionInFile(file protoreflect.FileDescriptor, seen map[protoreflect.FullName]bool) protoreflect.ExtensionDescriptor {
	if seen[file.FullName()] {
		return nil
	}
	seen[file.FullName()] = true
	extensions := file.Extensions()
	for i := 0; i < extensions.Len(); i++ {
		extension := extensions.Get(i)
		if string(extension.FullName()) == lifecycleExtensionName {
			return extension
		}
	}
	imports := file.Imports()
	for i := 0; i < imports.Len(); i++ {
		if extension := findLifecycleExtensionInFile(imports.Get(i), seen); extension != nil {
			return extension
		}
	}
	return nil
}

func walkMessages(messages protoreflect.MessageDescriptors, visit func(protoreflect.MessageDescriptor)) {
	for i := 0; i < messages.Len(); i++ {
		message := messages.Get(i)
		visit(message)
		walkMessages(message.Messages(), visit)
	}
}

type lifecycleGraph struct {
	states       map[string]bool
	transitions  []lifecycleTransition
	timers       []lifecycleTimer
	initialState string
	genesisEvent string
	budget       int64
}

type lifecycleTransition struct{ from, event, to string }
type lifecycleTimer struct {
	name          string
	within        int64
	maximumWithin int64
	timeoutKey    string
	covers        []string
	deadline      string
}

func validateLifecycle(message protoreflect.Message, envelope protoreflect.MessageDescriptor, files []descriptor.FileDescriptor) []string {
	graph, problems := readLifecycle(message)
	if len(problems) > 0 {
		return problems
	}
	problems = append(problems, validateLifecycleShape(graph, envelope, files)...)
	problems = append(problems, validateLifecyclePaths(graph)...)
	return problems
}

func readLifecycle(message protoreflect.Message) (lifecycleGraph, []string) {
	graph := lifecycleGraph{states: map[string]bool{}}
	fields := message.Descriptor().Fields()
	stringField := func(name string) string {
		field := fields.ByName(protoreflect.Name(name))
		if field == nil || !message.Has(field) {
			return ""
		}
		return message.Get(field).String()
	}
	graph.initialState = stringField("initial_state")
	graph.genesisEvent = stringField("genesis_event")
	if field := fields.ByName("budget"); field != nil && message.Has(field) {
		budget := message.Get(field).Message()
		seconds := budget.Get(budget.Descriptor().Fields().ByName("seconds")).Int()
		nanos := budget.Get(budget.Descriptor().Fields().ByName("nanos")).Int()
		if seconds < 0 || nanos < 0 || (seconds == 0 && nanos == 0) {
			return graph, []string{"budget must be positive"}
		}
		if nanos != 0 {
			seconds++
		}
		graph.budget = seconds
	}
	if graph.budget == 0 {
		return graph, []string{"budget must be positive"}
	}
	for _, state := range repeatedMessages(message, "states") {
		fields := state.Descriptor().Fields()
		name := state.Get(fields.ByName("name")).String()
		if name == "" {
			return graph, []string{"states must have names"}
		}
		if _, exists := graph.states[name]; exists {
			return graph, []string{fmt.Sprintf("state %q is declared more than once", name)}
		}
		graph.states[name] = state.Get(fields.ByName("terminal")).Bool()
	}
	for _, transition := range repeatedMessages(message, "transitions") {
		fields := transition.Descriptor().Fields()
		graph.transitions = append(graph.transitions, lifecycleTransition{
			from:  transition.Get(fields.ByName("from")).String(),
			event: transition.Get(fields.ByName("event")).String(),
			to:    transition.Get(fields.ByName("to")).String(),
		})
	}
	for _, timer := range repeatedMessages(message, "timers") {
		fields := timer.Descriptor().Fields()
		readDuration := func(name protoreflect.Name) int64 {
			duration := timer.Get(fields.ByName(name)).Message()
			seconds := duration.Get(duration.Descriptor().Fields().ByName("seconds")).Int()
			nanos := duration.Get(duration.Descriptor().Fields().ByName("nanos")).Int()
			if nanos != 0 {
				seconds++
			}
			return seconds
		}
		within := readDuration("within")
		maximumWithin := readDuration("maximum_within")
		covers := timer.Get(fields.ByName("covers")).List()
		covered := make([]string, covers.Len())
		for i := range covered {
			covered[i] = covers.Get(i).String()
		}
		graph.timers = append(graph.timers, lifecycleTimer{
			name: timer.Get(fields.ByName("name")).String(), within: within, maximumWithin: maximumWithin,
			timeoutKey: timer.Get(fields.ByName("timeout_config_key")).String(), covers: covered,
			deadline: timer.Get(fields.ByName("on_deadline")).String(),
		})
	}
	return graph, nil
}

func repeatedMessages(message protoreflect.Message, name protoreflect.Name) []protoreflect.Message {
	field := message.Descriptor().Fields().ByName(name)
	if field == nil || !message.Has(field) {
		return nil
	}
	list := message.Get(field).List()
	values := make([]protoreflect.Message, list.Len())
	for i := range values {
		values[i] = list.Get(i).Message()
	}
	return values
}

func validateLifecycleShape(graph lifecycleGraph, envelope protoreflect.MessageDescriptor, files []descriptor.FileDescriptor) []string {
	var problems []string
	if graph.initialState == "" || !hasState(graph, graph.initialState) {
		problems = append(problems, "initial_state must name a declared state")
	}
	if graph.genesisEvent == "" || !oneofField(envelope, graph.genesisEvent) {
		problems = append(problems, "genesis_event must name a field in an event oneof")
	}
	events := map[string]bool{}
	for i := 0; i < envelope.Oneofs().Len(); i++ {
		oneof := envelope.Oneofs().Get(i)
		for j := 0; j < oneof.Fields().Len(); j++ {
			events[string(oneof.Fields().Get(j).Name())] = true
		}
	}
	for _, transition := range graph.transitions {
		if !hasState(graph, transition.from) || !hasState(graph, transition.to) {
			problems = append(problems, fmt.Sprintf("transition %q -> %q names an undeclared state", transition.from, transition.to))
		}
		if transition.event == "" || !events[transition.event] {
			problems = append(problems, fmt.Sprintf("transition event %q is not in the event oneof", transition.event))
		}
	}
	for event := range events {
		if event == graph.genesisEvent {
			continue
		}
		found := false
		for _, transition := range graph.transitions {
			if transition.event == event {
				found = true
				break
			}
		}
		if !found {
			problems = append(problems, fmt.Sprintf("event %q is not genesis_event and has no transition", event))
		}
	}
	for state, terminal := range graph.states {
		if !terminal {
			continue
		}
		for _, transition := range graph.transitions {
			if transition.from == state {
				problems = append(problems, fmt.Sprintf("terminal state %q has an outgoing transition", state))
				break
			}
		}
	}
	for _, timer := range graph.timers {
		if findMessage(files, timer.deadline) == nil {
			problems = append(problems, fmt.Sprintf("timer %q deadline command %q is not a declared message", timer.name, timer.deadline))
		}
	}
	seenTimers := map[string]bool{}
	for _, timer := range graph.timers {
		if timer.name == "" || timer.within <= 0 || timer.maximumWithin <= 0 || timer.within > timer.maximumWithin || timer.timeoutKey == "" || timer.deadline == "" || len(timer.covers) == 0 {
			problems = append(problems, fmt.Sprintf("timer %q must have a positive default timeout no greater than its maximum, coverage, deadline command, and timeout config key", timer.name))
		}
		for _, covered := range timer.covers {
			if !hasState(graph, covered) {
				problems = append(problems, fmt.Sprintf("timer %q covers undeclared state %q", timer.name, covered))
			}
		}
		if seenTimers[timer.name] {
			problems = append(problems, fmt.Sprintf("timer %q is declared more than once", timer.name))
		}
		seenTimers[timer.name] = true
		if timerHasReentry(graph, timer) {
			problems = append(problems, fmt.Sprintf("timer %q covers a non-contiguous state horizon", timer.name))
		}
	}
	return problems
}

func findMessage(files []descriptor.FileDescriptor, name string) protoreflect.MessageDescriptor {
	for _, file := range files {
		var found protoreflect.MessageDescriptor
		walkMessages(file.ProtoreflectFileDescriptor().Messages(), func(message protoreflect.MessageDescriptor) {
			if string(message.FullName()) == name {
				found = message
			}
		})
		if found != nil {
			return found
		}
	}
	return nil
}

func timerHasReentry(graph lifecycleGraph, timer lifecycleTimer) bool {
	covered := map[string]bool{}
	for _, state := range timer.covers {
		covered[state] = true
	}
	var walk func(string, bool, map[string]bool) bool
	walk = func(state string, leftHorizon bool, path map[string]bool) bool {
		for _, transition := range graph.transitions {
			if transition.from != state || transition.to == state || path[transition.to] {
				continue
			}
			nextLeft := leftHorizon || !covered[transition.to]
			if leftHorizon && covered[transition.to] {
				return true
			}
			nextPath := cloneMap(path)
			nextPath[transition.to] = true
			if walk(transition.to, nextLeft, nextPath) {
				return true
			}
		}
		return false
	}
	for _, start := range timer.covers {
		if walk(start, false, map[string]bool{start: true}) {
			return true
		}
	}
	return false
}

func validateLifecyclePaths(graph lifecycleGraph) []string {
	var problems []string
	for name := range graph.states {
		if !reachable(graph, graph.initialState, name) {
			problems = append(problems, fmt.Sprintf("state %q is unreachable from initial_state", name))
		}
		if !graph.states[name] && !canReachTerminal(graph, name, map[string]bool{}) {
			problems = append(problems, fmt.Sprintf("state %q cannot reach a terminal state", name))
		}
	}
	if graph.budget > 0 {
		if max, ok := longestTimerPath(graph); ok && max > graph.budget {
			problems = append(problems, fmt.Sprintf("longest timer path is %ds, exceeding budget %ds", max, graph.budget))
		}
	}
	if hasCycle(graph) {
		problems = append(problems, "lifecycle graph contains a cycle other than an explicit self-loop")
	}
	return problems
}

func hasCycle(graph lifecycleGraph) bool {
	var visit func(string, map[string]bool, map[string]bool) bool
	visit = func(state string, visiting, visited map[string]bool) bool {
		if visiting[state] {
			return true
		}
		if visited[state] {
			return false
		}
		visiting[state] = true
		for _, transition := range graph.transitions {
			if transition.from == state && transition.to != state && visit(transition.to, visiting, visited) {
				return true
			}
		}
		delete(visiting, state)
		visited[state] = true
		return false
	}
	return visit(graph.initialState, map[string]bool{}, map[string]bool{})
}

func hasState(graph lifecycleGraph, state string) bool { _, ok := graph.states[state]; return ok }

func oneofField(message protoreflect.MessageDescriptor, name string) bool {
	for i := 0; i < message.Oneofs().Len(); i++ {
		oneof := message.Oneofs().Get(i)
		for j := 0; j < oneof.Fields().Len(); j++ {
			if string(oneof.Fields().Get(j).Name()) == name {
				return true
			}
		}
	}
	return false
}

func reachable(graph lifecycleGraph, start, target string) bool {
	seen := map[string]bool{}
	stack := []string{start}
	for len(stack) > 0 {
		state := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if state == target {
			return true
		}
		if seen[state] {
			continue
		}
		seen[state] = true
		for _, transition := range graph.transitions {
			if transition.from == state && transition.to != state {
				stack = append(stack, transition.to)
			}
		}
	}
	return false
}

func canReachTerminal(graph lifecycleGraph, state string, seen map[string]bool) bool {
	if graph.states[state] {
		return true
	}
	if seen[state] {
		return false
	}
	seen[state] = true
	for _, transition := range graph.transitions {
		if transition.from == state && transition.to != state && canReachTerminal(graph, transition.to, seen) {
			return true
		}
	}
	return false
}

func longestTimerPath(graph lifecycleGraph) (int64, bool) {
	var visit func(string, map[string]bool, map[string]bool) (int64, bool)
	visit = func(state string, seen, usedTimers map[string]bool) (int64, bool) {
		if graph.states[state] {
			return 0, true
		}
		if seen[state] {
			return 0, false
		}
		seen[state] = true
		best, found := int64(0), false
		for _, transition := range graph.transitions {
			if transition.from != state || transition.to == state {
				continue
			}
			nextSeen := cloneMap(seen)
			nextUsed := cloneMap(usedTimers)
			weight := timerWeight(graph, state, nextUsed)
			next, ok := visit(transition.to, nextSeen, nextUsed)
			if !ok {
				continue
			}
			candidate := next + weight
			if !found || candidate > best {
				best, found = candidate, true
			}
		}
		return best, found
	}
	return visit(graph.initialState, map[string]bool{}, map[string]bool{})
}

func timerWeight(graph lifecycleGraph, state string, usedTimers map[string]bool) int64 {
	var weight int64
	for _, timer := range graph.timers {
		if slices.Contains(timer.covers, state) && !usedTimers[timer.name] {
			weight += timer.maximumWithin
			usedTimers[timer.name] = true
		}
	}
	return weight
}

func cloneMap(values map[string]bool) map[string]bool {
	copy := make(map[string]bool, len(values)+1)
	for key, value := range values {
		copy[key] = value
	}
	return copy
}
