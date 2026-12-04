"""Loopback OAuth and MCP authority fixture for native reload acceptance."""

import http.server
import json
import sys
import threading

log_path = sys.argv[1]
lock = threading.Lock()
metadata_ready = threading.Event()
if len(sys.argv) < 3 or sys.argv[2] != "gate-metadata":
    metadata_ready.set()


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def reply(self, value, status=200, headers=None):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    def note(self, value):
        with lock, open(log_path, "a") as log:
            log.write(json.dumps(value) + "\n")

    def do_GET(self):
        self.note({"method": "GET", "path": self.path})
        if self.path == "/fixture/release-metadata":
            metadata_ready.set()
            self.reply({"released": True})
            return
        if "oauth-authorization-server" in self.path or "openid-configuration" in self.path:
            if not metadata_ready.wait(15):
                self.reply({"error": "fixture metadata gate expired"}, 503)
                return
        if self.path == "/.well-known/oauth-authorization-server/issuer":
            body = b"<html>not metadata</html>"
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if "oauth-protected-resource" in self.path:
            resource = base + ("/probe" if self.path.endswith("/probe") else "/new" if self.path.endswith("/new") else "/old")
            self.reply({"resource": resource, "authorization_servers": [base + "/issuer" if resource.endswith("/probe") else base]})
        elif "oauth-authorization-server" in self.path or "openid-configuration" in self.path:
            self.reply({"issuer": base + "/issuer" if self.path.endswith("/issuer") else base, "authorization_endpoint": base + "/authorize",
                        "token_endpoint": base + "/token", "registration_endpoint": base + "/register",
                        "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["none"],
                        "grant_types_supported": ["authorization_code", "refresh_token"]})
        else:
            self.reply({}, 405)

    def do_DELETE(self):
        self.note({"method": "DELETE", "path": self.path})
        self.reply({})

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == "/token":
            self.note({"method": "token"})
            self.reply({"access_token": "fixture-old-access", "refresh_token": "fixture-old-refresh",
                        "token_type": "Bearer", "expires_in": 3600})
            return
        if self.path == "/register":
            self.reply({"client_id": "fixture-client"}, 201)
            return
        request = json.loads(body)
        method = request.get("method")
        self.note({"method": method, "path": self.path,
                   "authorization": self.headers.get("Authorization")})
        if self.path == "/probe" and self.headers.get("Authorization") != "Bearer fixture-old-access":
            self.reply({"error": "authentication_required"}, 401,
                       {"WWW-Authenticate": 'Bearer resource_metadata="' + base + '/.well-known/oauth-protected-resource/probe"'})
            return
        if "id" not in request:
            self.reply({}, 202)
            return
        if method == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"],
                      "capabilities": {"tools": {}, "resources": {}},
                      "serverInfo": {"name": "oauth-fixture", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "authority_" + self.path.strip("/"),
                                  "inputSchema": {"type": "object"}}]}
        elif method == "resources/list":
            result = {"resources": [{"uri": "test://authority", "name": "authority"}]}
        elif method == "resources/read":
            result = {"contents": [{"uri": "test://authority", "text": "authority" + self.path}]}
        else:
            self.reply({"jsonrpc": "2.0", "id": request["id"],
                        "error": {"code": -32601, "message": "unsupported"}})
            return
        self.reply({"jsonrpc": "2.0", "id": request["id"], "result": result},
                   headers={"Mcp-Session-Id": "fixture"})


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
base = "http://127.0.0.1:" + str(server.server_port)
print(base, flush=True)
threading.Thread(target=server.serve_forever, daemon=True).start()
# The test holds stdin open; EOF means it finished or died, so a killed test leaves no server behind.
sys.stdin.read()
