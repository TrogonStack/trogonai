// Run with go test -v llama_swap_test.go and llama-swap v275 on PATH.
package probe

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptrace"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// The router starts a fresh copy of the test executable for each worker.
func TestMain(m *testing.M) {
	if len(os.Args) != 4 || os.Args[1] != "worker" {
		os.Exit(m.Run())
	}
	name, addr := os.Args[2], os.Args[3]
	mux := http.NewServeMux()
	mux.HandleFunc("/health", func(w http.ResponseWriter, r *http.Request) { fmt.Fprint(w, "{}") })
	mux.HandleFunc("/v1/chat/completions", func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Model    string
			Messages []struct{ Content string }
		}
		if json.NewDecoder(r.Body).Decode(&req) != nil || len(req.Messages) != 1 {
			w.WriteHeader(400)
			return
		}
		tag := req.Messages[0].Content
		switch tag {
		case "first", "second", "other", "resume", "rewrite":
		default:
			w.WriteHeader(400)
			return
		}
		// Record the ID at the worker before any response translation.
		if err := os.WriteFile(tag, []byte(name+"/"+req.Model), 0600); err != nil {
			w.WriteHeader(500)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprint(w, "data: {}\n\n")
		w.(http.Flusher).Flush()
		if tag == "first" || tag == "second" {
			deadline := time.Now().Add(15 * time.Second)
			for !exists("release-" + tag) {
				if time.Now().After(deadline) || r.Context().Err() != nil {
					return
				}
				time.Sleep(10 * time.Millisecond)
			}
		}
		fmt.Fprint(w, "data: [DONE]\n\n")
	})
	if err := http.ListenAndServe(addr, mux); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func exists(path string) bool { _, err := os.Stat(path); return err == nil }

func await(t *testing.T, what string, ready func() bool) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for !ready() {
		if time.Now().After(deadline) {
			t.Fatal("Timed out waiting for", what)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

type router struct{ dir, url string }

func start(t *testing.T) router {
	t.Helper()
	version, err := exec.Command("llama-swap", "-version").CombinedOutput()
	if err != nil || !strings.Contains(string(version), "v275 ") {
		t.Fatalf("Need llama-swap v275 on PATH. Got %s (%v)", version, err)
	}
	dir := t.TempDir()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(exe, filepath.Join(dir, "worker")); err != nil {
		t.Fatal(err)
	}
	var listeners []net.Listener
	address := func() string {
		l, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		listeners = append(listeners, l)
		return l.Addr().String()
	}
	defer func() {
		for _, l := range listeners {
			l.Close()
		}
	}()
	addr := address()
	config := `globalTTL: 0
captureBuffer: 0
logLevel: error
healthCheckTimeout: 10
routing:
  router:
    use: capacity
    settings:
      capacity:
        pools: {slot: 1}
  scheduler: {use: fifo}
models:
`
	for _, name := range []string{"alpha", "beta", "changed"} {
		backend := address()
		config += fmt.Sprintf(`  %[1]s:
    cmd: ./worker worker %[1]s %[2]s
    proxy: http://%[2]s
    capacities: {slot: 1}
    concurrencyLimit: 4
    checkEndpoint: /health
`, name, backend)
		if name == "changed" {
			config += "    useModelName: different\n"
		}
	}
	if err := os.WriteFile(filepath.Join(dir, "config.yaml"), []byte(config), 0600); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command("llama-swap", "-config", "config.yaml", "-listen", addr)
	cmd.Dir = dir
	cmd.Stderr = os.Stderr
	for _, l := range listeners {
		l.Close()
	}
	listeners = nil
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cmd.Process.Signal(os.Interrupt)
		timer := time.AfterFunc(10*time.Second, func() { cmd.Process.Kill() })
		defer timer.Stop()
		if err := cmd.Wait(); err != nil {
			t.Error(err)
		}
	})
	await(t, "router", func() bool {
		c, err := net.DialTimeout("tcp", addr, 100*time.Millisecond)
		if err != nil {
			return false
		}
		c.Close()
		return true
	})
	return router{dir, "http://" + addr + "/v1/chat/completions"}
}

func (r router) chat(ctx context.Context, model, tag, want string) error {
	body, _ := json.Marshal(map[string]any{"model": model, "stream": true, "messages": []map[string]string{{"role": "user", "content": tag}}})
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, r.url, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	client := http.Client{Timeout: 25 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(resp.Body)
	if err != nil || resp.StatusCode != 200 || !bytes.Contains(data, []byte("data: [DONE]")) {
		return fmt.Errorf("%s incomplete: %s (%v)", tag, resp.Status, err)
	}
	got, err := os.ReadFile(filepath.Join(r.dir, tag))
	if err != nil || string(got) != want {
		return fmt.Errorf("%s reached %q, want %q (%v)", tag, got, want, err)
	}
	return nil
}

func TestSwitch(t *testing.T) {
	r := start(t)
	stream := func(ctx context.Context, model, tag string) <-chan error {
		done := make(chan error, 1)
		go func() { done <- r.chat(ctx, model, tag, model+"/"+model) }()
		return done
	}
	tags := []string{"first", "second"}
	var replies []<-chan error
	for _, tag := range tags {
		replies = append(replies, stream(t.Context(), "alpha", tag))
		await(t, tag, func() bool { return exists(filepath.Join(r.dir, tag)) })
	}
	sent := make(chan error, 1)
	ctx := httptrace.WithClientTrace(t.Context(), &httptrace.ClientTrace{WroteRequest: func(info httptrace.WroteRequestInfo) { sent <- info.Err }})
	other := stream(ctx, "beta", "other")
	select {
	case err := <-sent:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Competing request was not sent")
	}
	for i, tag := range tags {
		select {
		case err := <-other:
			t.Fatalf("Competing request finished before %s (%v)", tag, err)
		case <-time.After(250 * time.Millisecond):
		}
		if exists(filepath.Join(r.dir, "other")) {
			t.Fatal("Competing request reached beta before", tag, "finished")
		}
		if err := os.WriteFile(filepath.Join(r.dir, "release-"+tag), nil, 0600); err != nil {
			t.Fatal(err)
		}
		if err := <-replies[i]; err != nil {
			t.Fatal(err)
		}
	}
	if err := <-other; err != nil {
		t.Fatal(err)
	}
	if err := r.chat(t.Context(), "alpha", "resume", "alpha/alpha"); err != nil {
		t.Fatal(err)
	}
}

func TestRewrite(t *testing.T) {
	if err := start(t).chat(t.Context(), "changed", "rewrite", "changed/different"); err != nil {
		t.Fatal(err)
	}
}
