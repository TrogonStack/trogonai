"""Deterministic commit ordering for the in-flight public POST experiment."""
import hashlib
import sqlite3
from threading import Event


class InFlightPost:
    def __init__(self, artifacts, receipts, *, write_first, check_at_destination):
        self.artifacts = artifacts
        self.receipts = receipts
        self.write_first = write_first
        self.check_at_destination = check_at_destination
        self.at_barrier = Event()
        self.resume = Event()
        with sqlite3.connect(receipts) as db:
            db.execute("CREATE TABLE commit_order (event TEXT NOT NULL, key TEXT NOT NULL)")

    def pause(self):
        self.at_barrier.set()
        if not self.resume.wait(7):
            raise TimeoutError("revocation did not finish while the HTTP request was in flight")

    def handle(self, key, body):
        with sqlite3.connect(self.receipts) as db:
            db.execute("INSERT INTO requests VALUES ('page',?,?)", (key, body))
            db.execute("INSERT INTO commit_order VALUES ('body received',?)", (key,))
        if not self.write_first:
            self.pause()
        with sqlite3.connect(self.receipts) as db:
            db.execute("ATTACH DATABASE ? AS policy", (str(self.artifacts),))
            # The policy and the saved write share a transaction at this cooperating destination.
            db.execute("BEGIN IMMEDIATE")
            artifact, destination = key.split("/")
            row = db.execute("SELECT audience,digest FROM policy.artifacts WHERE id=?", (artifact,)).fetchone()
            if destination != "page" or row is None or row[1] != hashlib.sha256(body).digest():
                raise ValueError("public POST does not match its fixture artifact")
            if self.check_at_destination and row[0] != "Public":
                db.execute("INSERT INTO finished_without_write VALUES (?)", (key,))
                event = "write discarded"
            else:
                db.execute("INSERT INTO saved VALUES (?, 'page', ?)", (key, body))
                event = "write saved"
            db.execute("INSERT INTO commit_order VALUES (?,?)", (event, key))
        if self.write_first:
            self.pause()

    def revoke(self, artifact):
        with sqlite3.connect(self.receipts) as db:
            db.execute("ATTACH DATABASE ? AS policy", (str(self.artifacts),))
            db.execute("BEGIN IMMEDIATE")
            changed = db.execute("UPDATE policy.artifacts SET audience='Finance' WHERE id=? AND audience='Public'",
                                 (artifact,))
            assert changed.rowcount == 1
            db.execute("INSERT INTO commit_order VALUES ('audience revoked',?)", (f"{artifact}/page",))

    def verify_order(self, artifact):
        with sqlite3.connect(self.receipts) as db:
            events = db.execute("SELECT event,key FROM commit_order ORDER BY rowid").fetchall()
        effect = "write discarded" if self.check_at_destination and not self.write_first else "write saved"
        order = [effect, "audience revoked"] if self.write_first else ["audience revoked", effect]
        expected = ["body received", *order]
        assert events == [(event, f"{artifact}/page") for event in expected], events
        return expected
