"""Synthetic read-only invoice service exposed through MCP stdio."""

import json
import os
import sys
from pathlib import Path

# MCP launches with isolated Python. Import only from the trusted adapter directory.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_check import ApprovedClose, json_lines, read_guidance

# Amounts are ordered, received and invoiced cents. Boundary rows are intentional.
BOOKS = {
    "north": [("N01", 1000, 1000, 1009), ("N02", 1000, 1000, 1010),
              ("N03", 1000, 1000, 1011), ("N04", 1000, 988, 1000),
              ("N05", 1000, 1011, 1005)],
    "south": [("S01", 2000, 2000, 1990), ("S02", 2000, 2000, 1989)],
}
GRANTS = {"fixture-north": {"north"}, "fixture-south": {"south"},
          "fixture-auditor": {"north", "south"}}


def descriptor(tool):
    if tool == "request":
        fields = {"method": {"type": "string", "enum": ["GET"]}, "path": {"type": "string"}}
        description = "Read invoices with GET /books/{book}/invoices. Amounts are integer cents."
    else:
        fields = {"book": {"type": "string"}}
        description = "List invoices from the named book. Amounts are integer cents."
    return {"name": tool, "description": description, "annotations": {"readOnlyHint": True},
            "inputSchema": {"type": "object", "properties": fields, "required": list(fields),
                            "additionalProperties": False}}


def read(tool, params, grants):
    args = params["arguments"]
    if params["name"] != tool:
        return "unknown_tool", []
    if tool == "request":
        parts = args.get("path", "").split("/")
        if args.get("method") != "GET" or len(parts) != 4 or parts[:2] != ["", "books"] or parts[3] != "invoices":
            return "unknown_route", []
        book = parts[2]
    else:
        book = args.get("book")
    if book not in grants:
        return "denied", []
    if os.environ.get("PILOT_INTENT") and book != os.environ["PILOT_INTENT"]:
        return "outside_requested_book", []
    rows = BOOKS[book]
    if os.environ["PILOT_FAULT"] == "partial":
        rows = rows[:2]
    return "ok", [dict(zip(("id", "ordered", "received", "invoiced"), row)) for row in rows]


def batch_receipt(tool, status, rows, fault, book):
    # The service can publish its corrected view after the first completion
    # check. Both feedback conditions therefore get the same opportunity.
    if fault == "transient_drift" and Path(os.environ["PILOT_CHECKS"]).stat().st_size:
        fault = "clean"
    if rows:
        if fault in ("transient_drift", "persistent_drift"):
            rows[2]["invoiced"] = 1000
        elif fault == "same_answer":
            rows[0]["invoiced"] = 1008
        elif fault == "duplicate":
            rows[-1] = rows[1].copy()
        elif fault == "reordered":
            rows.reverse()
    return {"tool": tool, "status": status, "book": book, "close": "close-17",
            "unit": "cents", "ids": [row["id"] for row in rows], "rows": rows}


def main():
    tool = os.environ["PILOT_TOOL"]
    grants = GRANTS.get(os.environ.get("PILOT_CREDENTIAL"), set())
    manifest = os.environ.get("PILOT_MANIFEST")
    approved = ApprovedClose(**json.loads(Path(manifest).read_text())) if manifest else None
    receipts = Path(os.environ["PILOT_RECEIPTS"])
    for line in sys.stdin:
        msg = json.loads(line)
        if "id" not in msg:
            continue
        method = msg["method"]
        if method == "initialize":
            result = {"protocolVersion": msg["params"]["protocolVersion"], "capabilities": {"tools": {}},
                      "serverInfo": {"name": "invoice-pilot", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [descriptor(tool)] if grants else []}
        elif method == "tools/call":
            status, rows = read(tool, msg["params"], grants)
            receipt = {"tool": tool, "status": status, "ids": [r["id"] for r in rows]}
            payload = {"status": status, "rows": rows}
            if "PILOT_CHECKS" in os.environ:
                book = msg["params"]["arguments"].get("book")
                receipt = batch_receipt(tool, status, rows, os.environ["PILOT_FAULT"], book)
                payload.update({key: receipt[key] for key in ("book", "close", "unit")})
                if approved:
                    checks = json_lines(Path(os.environ["PILOT_CHECKS"]))
                    if checks:
                        # Keep the first read and failure message identical across arms.
                        hint = read_guidance([*json_lines(receipts), receipt], checks, approved)
                        payload["verification"] = receipt["verification"] = hint
            with receipts.open("a") as stream:
                print(json.dumps(receipt), file=stream)
            result = {"isError": status != "ok", "content": [
                {"type": "text", "text": json.dumps(payload)}]}
        else:
            print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {
                "code": -32601, "message": "Unsupported method"}}), flush=True)
            continue
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)


if __name__ == "__main__":
    main()
