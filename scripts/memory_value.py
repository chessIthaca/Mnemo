#!/usr/bin/env python3
"""Measure how much curated memory changes the lead's decisions (research only).

Read-only analysis over three local, read-only sources:

  * Claude Code lead transcripts (one JSONL file per session),
  * the in-app lead transcript (``.coding/mnemo2/lead.json``),
  * the knowledge files (``.coding/knowledge/<type>/*.md``).

It writes two artifacts and changes nothing else:

  * the metrics document (``--out-data``),
  * a fixed, seeded judging sample as JSONL (``--out-sample``).

Definitions are the ones pinned in the plan: a *recall event* is one
``memory_search`` call or one ``RECALLED CONTEXT`` block appended by
``plan_create``; a hit counts as *used* when a later assistant text or
tool_use input of the same session repeats its uuid (or first 8 characters),
its knowledge file path, or its title without the typed prefix.

Standard library only. ``python scripts/memory_value.py --help``.
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import random
import re
import sys
from collections import Counter, defaultdict

DEFAULT_CLAUDE_DIRS = [
    "C:/Users/Carsten/.claude/projects/D--repos-Mnemo",
    "C:/Users/Carsten/.claude/projects/D--repos-FactoryGame",
]
DEFAULT_INAPP = "D:/repos/Mnemo/.coding/mnemo2/lead.json"
DEFAULT_KNOWLEDGE = [
    "D:/repos/Mnemo/.coding/knowledge",
    "D:/repos/FactoryGame/.coding/knowledge",
]
DEFAULT_DATA = ".coding/analysis/2026-12-07-curated-memory-value-data.json"
DEFAULT_SAMPLE = ".coding/analysis/2026-12-07-curated-memory-value-sample.jsonl"

SEED = 20261207
SAMPLE_SIZE = 40
SAMPLE_WINDOW_ASSISTANT = 6
SAMPLE_TEXT_CAP = 2000
SAMPLE_USER_CAP = 1500
SELF_ECHO_WINDOW = 5
SAME_SESSION_REREAD_GAP = 50

RECALL_TOOLS = {"memory_search"}
PLAN_TOOL = "plan_create"
WRITE_TOOLS = {"memory_write", "memory_supersede", "memory_update", "memory_amend"}
COMPARISON_TOOLS = {"session_search", "history_query"}
RECALL_TOOL_TYPES = {"SPEC", "DECISION", "HOW", "BUG", "PLAN", "REVIEW"}

HIT_RE = re.compile(
    r"\[(?P<tier>[A-Za-z][A-Za-z0-9_-]*)\]\s+(?P<title>.+?)\s*"
    r"\(id:\s*(?P<id>[0-9a-fA-F][0-9a-fA-F-]{7,})(?:\s*,[^)]*)?\)"
)
KNOWLEDGE_PATH_RE = re.compile(r"\.coding/knowledge/[^\s\"'()\[\]]+\.md")
COMPARISON_REF_RE = re.compile(r"([A-Za-z][A-Za-z0-9_-]{2,})\s+#(\d+)")
LINE_NUMBER_PREFIX_RE = re.compile(r"^\d+:\s*")
TRUNCATION_MARKERS = ("...", "\u2026")


# --------------------------------------------------------------------------
# small helpers
# --------------------------------------------------------------------------


def base_tool_name(name):
    """Return a tool's short name: the last ``__``-separated segment of an MCP name."""
    if not isinstance(name, str):
        return ""
    return name.rsplit("__", 1)[-1]


def record_type(title):
    """Classify a record title by its typed prefix, or ``other`` when it has none."""
    head = title.split(":", 1)[0].strip().upper()
    return head if head in RECALL_TOOL_TYPES else "other"


def strip_prefix(title):
    """Drop a leading typed prefix (``HOW:``, ``BUG:`` ...) from a title."""
    head, sep, rest = title.partition(":")
    if sep and head.strip().upper() in RECALL_TOOL_TYPES:
        return rest.strip()
    return title.strip()


def normalize_title(title):
    """Lowercase a title, drop its typed prefix and collapse whitespace."""
    return " ".join(strip_prefix(str(title)).lower().split())


def normalize_text(text):
    """Lowercase text and use forward slashes so Windows paths still match."""
    return str(text).lower().replace("\\", "/")


def flatten_strings(value):
    """Yield every string inside a nested JSON value (dicts and lists included)."""
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from flatten_strings(item)
    elif isinstance(value, (list, tuple)):
        for item in value:
            yield from flatten_strings(item)


def block_text(content):
    """Flatten a tool_result content value (a string or nested blocks) into text."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, dict):
        text = content.get("text")
        if isinstance(text, str):
            return text
        return json.dumps(content)
    if isinstance(content, (list, tuple)):
        return "\n".join(block_text(item) for item in content)
    return str(content)


def parse_hits(section):
    """Extract the ranked hit list (tier, title, id, rank) from a recall answer section."""
    hits = []
    seen = set()
    for match in HIT_RE.finditer(section):
        hit_id = match.group("id").lower()
        if hit_id in seen:
            continue
        seen.add(hit_id)
        hits.append(
            {
                "id": hit_id,
                "title": match.group("title").strip(),
                "tier": match.group("tier").lower(),
                "rank": len(hits) + 1,
            }
        )
    return hits


def knowledge_relative_path(directory, path):
    """Return the ``.coding/knowledge/...`` relative form of a knowledge file path."""
    tail = os.path.relpath(path, directory).replace(os.sep, "/")
    return ".coding/knowledge/" + tail


def project_label(directory):
    """Derive a short project label from a Claude Code transcript directory name."""
    name = os.path.basename(os.path.normpath(directory))
    if name.startswith("D--repos-"):
        return name[len("D--repos-"):]
    if name.startswith("D--"):
        return name[len("D--"):]
    return name


def read_front_matter(path):
    """Parse the leading ``+++`` TOML front matter of a knowledge file, tolerantly."""
    meta = {}
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            if handle.readline().strip() != "+++":
                return meta
            for _ in range(40):
                line = handle.readline()
                if not line or line.strip() == "+++":
                    break
                if "=" not in line:
                    continue
                key, _, value = line.partition("=")
                meta[key.strip().lower()] = value.strip().strip("\"'")
    except OSError:
        return {}
    return meta


def load_knowledge(directories):
    """Index the live knowledge files: title map for hit needles and per-type counts."""
    by_title = {}
    records = []
    for directory in directories:
        if not os.path.isdir(directory):
            continue
        for path in sorted(glob.glob(os.path.join(directory, "*", "*.md"))):
            type_dir = os.path.basename(os.path.dirname(path)).lower()
            if type_dir not in ("spec", "decision", "bug", "how", "plan", "review"):
                continue
            meta = read_front_matter(path)
            title = meta.get("title") or os.path.splitext(os.path.basename(path))[0]
            superseded = bool(meta.get("superseded_by")) or meta.get("status", "").lower() == "superseded"
            rel = knowledge_relative_path(directory, path)
            records.append(
                {
                    "path": rel,
                    "title": str(title),
                    "type": type_dir.upper(),
                    "live": not superseded,
                }
            )
            key = normalize_title(title)
            if key and key not in by_title:
                by_title[key] = rel
    return {"records": records, "by_title": by_title}


def comparison_needles(answer):
    """Build the needles whose later reuse marks a session_search answer as used.

    A needle is a worker id, a ``worker #seq`` reference, or a quoted line
    fragment of at least 25 characters from the answer.
    """
    needles = []
    for match in COMPARISON_REF_RE.finditer(answer):
        worker = match.group(1).lower()
        needles.append(worker)
        needles.append("%s #%s" % (worker, match.group(2)))
    for line in answer.splitlines():
        text = line.strip()
        if not text:
            continue
        text = LINE_NUMBER_PREFIX_RE.sub("", text)
        if " #" in text:
            _, _, tail = text.partition(": ")
            if tail.strip():
                text = tail
        text = normalize_text(text)
        for marker in TRUNCATION_MARKERS:
            if text.startswith(marker):
                text = text[len(marker):].strip()
            if text.endswith(marker):
                text = text[: -len(marker)].strip()
        if len(text) >= 25:
            needles.append(" ".join(text.split()))
    seen = set()
    out = []
    for needle in needles:
        if needle and needle not in seen:
            seen.add(needle)
            out.append(needle)
    return out


# --------------------------------------------------------------------------
# transcript scanning
# --------------------------------------------------------------------------


class Message:
    """One transcript message: its index, role, text blocks, tool calls and tool results."""

    __slots__ = ("index", "seq", "role", "texts", "calls", "results")

    def __init__(self, index, role):
        self.index = index
        self.seq = 0
        self.role = role
        self.texts = []
        self.calls = []
        self.results = []


class Scanner:
    """Stream one transcript source and record its recall events, writes and hit use."""

    def __init__(self, label, path, kind, knowledge_by_title):
        self.label = label
        self.path = path.replace("\\", "/")
        self.kind = kind
        self.knowledge_by_title = knowledge_by_title
        self.lines = 0
        self.messages = 0
        self.skipped = 0
        self.seq = 0
        self.events = []
        self.writes = []
        self.comparisons = []
        self.answer_chars = 0
        self.last_user_text = ""
        self.pending_calls = {}
        self.pending_writes = {}
        self.pending_windows = []
        self.open_needles = {}
        self.dead_needles = set()
        self.needles_by_first = {}

    # -- message intake ----------------------------------------------------

    def build_message(self, content, role, index):
        """Build a Message from a Claude Code ``message.content`` value."""
        message = Message(index, role)
        if isinstance(content, str):
            message.texts.append(content)
        elif isinstance(content, list):
            for block in content:
                if not isinstance(block, dict):
                    continue
                block_type = block.get("type")
                if block_type == "text":
                    text = block.get("text")
                    if isinstance(text, str):
                        message.texts.append(text)
                elif block_type == "tool_use":
                    message.calls.append(
                        {
                            "id": block.get("id"),
                            "tool": base_tool_name(block.get("name")),
                            "name": block.get("name"),
                            "input": block.get("input") if isinstance(block.get("input"), dict) else {},
                        }
                    )
                elif block_type == "tool_result":
                    message.results.append(
                        {
                            "tool_use_id": block.get("tool_use_id"),
                            "text": block_text(block.get("content")),
                        }
                    )
        return message

    def build_inapp_message(self, raw, index):
        """Build a Message from an OpenAI-style in-app lead transcript message."""
        role = raw.get("role") or ""
        message = Message(index, role)
        content = raw.get("content")
        if isinstance(content, str) and content and role in ("user", "assistant"):
            message.texts.append(content)
        for call in raw.get("tool_calls") or []:
            if not isinstance(call, dict):
                continue
            arguments = call.get("arguments")
            if isinstance(arguments, str):
                try:
                    arguments = json.loads(arguments)
                except ValueError:
                    arguments = {"_raw": arguments}
            message.calls.append(
                {
                    "id": call.get("id"),
                    "tool": base_tool_name(call.get("name")),
                    "name": call.get("name"),
                    "input": arguments if isinstance(arguments, dict) else {},
                }
            )
        if role == "tool":
            message.results.append(
                {
                    "tool_use_id": raw.get("tool_call_id"),
                    "text": content if isinstance(content, str) else block_text(content),
                }
            )
        return message

    # -- one message -------------------------------------------------------

    def feed(self, message):
        """Process one message in order: hit use, sample windows, then calls and results."""
        self.messages += 1
        self.seq += 1
        message.seq = self.seq
        if message.role == "assistant":
            self._scan_hit_use(message)
            self._collect_window(message)
        elif message.role == "user":
            text = "\n".join(part for part in message.texts if part.strip())
            if text.strip():
                self.last_user_text = text
        for call in message.calls:
            self.pending_calls[call["id"]] = dict(call, seq=message.seq, index=message.index)
            self._on_write_call(call, message)
        for result in message.results:
            self._on_result(result, message)

    # -- hit use -----------------------------------------------------------

    def _scan_hit_use(self, message):
        """Mark hits (and comparisons) used when this assistant message repeats a needle."""
        parts = list(message.texts)
        for call in message.calls:
            parts.extend(flatten_strings(call["input"]))
        if not parts:
            return
        haystack = normalize_text("\n".join(parts))
        if not haystack:
            return
        found = []
        for char in set(haystack):
            for needle in self.needles_by_first.get(char, ()):
                if needle in self.dead_needles:
                    continue
                if needle in haystack:
                    found.append(needle)
        for needle in sorted(found):
            for owner in self.open_needles.pop(needle, ()):
                if owner[0] == "hit":
                    hit = self.events[owner[1]]["hits"][owner[2]]
                    if hit["used"] or hit["self_echo"]:
                        continue
                    hit["used"] = True
                    hit["used_at"] = message.index
                    hit["used_by"] = needle[:120]
                elif owner[0] == "cmp":
                    entry = self.comparisons[owner[1]]
                    if entry["used"]:
                        continue
                    entry["used"] = True
                    entry["used_at"] = message.index
                    entry["used_by"] = needle[:120]
            self.dead_needles.add(needle)

    def _open_needle(self, needle, owner):
        """Register one needle for hit-use scanning, grouped by its first character."""
        if not needle:
            return
        self.open_needles.setdefault(needle, []).append(owner)
        self.needles_by_first.setdefault(needle[0], set()).add(needle)

    def _hit_needles(self, hit):
        """Return the needles whose presence in the lead's own text marks a hit used."""
        out = [hit["id"]]
        if len(hit["id"]) > 8:
            out.append(hit["id"][:8])
        path = self.knowledge_by_title.get(normalize_title(hit["title"]))
        if path:
            out.append(normalize_text(path))
        title = normalize_title(hit["title"])
        if title:
            out.append(title)
        return out

    # -- sample windows ----------------------------------------------------

    def _collect_window(self, message):
        """Append this assistant message to the sample window of each pending event."""
        if not self.pending_windows:
            return
        entry = {
            "index": message.index,
            "text": "\n".join(message.texts)[:SAMPLE_TEXT_CAP],
            "tool_use": [
                {"name": call["name"], "input": json.dumps(call["input"])[:SAMPLE_TEXT_CAP]}
                for call in message.calls
            ],
        }
        still_pending = []
        for event in self.pending_windows:
            event["window"].append(entry)
            if len(event["window"]) < SAMPLE_WINDOW_ASSISTANT:
                still_pending.append(event)
        self.pending_windows = still_pending

    # -- tool results ------------------------------------------------------

    def _on_result(self, result, message):
        """Route one tool result to the recall, comparison or write bookkeeping."""
        call = self.pending_calls.pop(result["tool_use_id"], None)
        if call is None:
            return
        tool = call["tool"]
        text = result["text"]
        if tool in RECALL_TOOLS:
            self._add_event("explicit", call, text)
        elif tool == PLAN_TOOL and "RECALLED CONTEXT" in text:
            self._add_event("auto", call, text)
        elif tool in COMPARISON_TOOLS:
            self._add_comparison(call, text)
        elif tool in WRITE_TOOLS:
            self._finish_write(call, text)

    def _add_event(self, kind, call, answer):
        """Record one recall event and open its hits for later hit-use detection."""
        section = answer
        if kind == "auto":
            position = answer.find("RECALLED CONTEXT")
            section = answer[position:]
        raw_hits = parse_hits(section)
        hits = []
        for raw in raw_hits:
            hits.append(
                {
                    "id": raw["id"],
                    "title": raw["title"],
                    "tier": raw["tier"],
                    "rank": raw["rank"],
                    "type": record_type(raw["title"]),
                    "used": False,
                    "used_by": None,
                    "used_at": None,
                    "self_echo": False,
                }
            )
        event = {
            "source": self.label,
            "session": os.path.basename(self.path),
            "session_file": self.path,
            "kind": kind,
            "index": call["index"],
            "seq": call["seq"],
            "call": {"name": call["name"], "input": call["input"]},
            "answer_chars": len(answer),
            "answer": answer,
            "preceding_user": self.last_user_text[:SAMPLE_USER_CAP],
            "window": [],
            "hits": hits,
        }
        recent_writes = [write for write in self.writes if call["seq"] - write["seq"] <= SELF_ECHO_WINDOW]
        for hit_index, hit in enumerate(hits):
            hit["self_echo"] = self._is_self_echo(hit, recent_writes)
            if hit["self_echo"]:
                continue
            for needle in self._hit_needles(hit):
                self._open_needle(needle, ("hit", len(self.events), hit_index))
        self.answer_chars += len(answer)
        self.events.append(event)
        self.pending_windows.append(event)

    def _add_comparison(self, call, answer):
        """Record one session_search/history_query call and open its quote needles."""
        entry = {
            "source": self.label,
            "session": os.path.basename(self.path),
            "tool": call["tool"],
            "index": call["index"],
            "seq": call["seq"],
            "used": False,
            "used_by": None,
            "used_at": None,
        }
        index = len(self.comparisons)
        self.comparisons.append(entry)
        if call["tool"] == "session_search":
            for needle in comparison_needles(answer):
                self._open_needle(needle, ("cmp", index))

    # -- writes ------------------------------------------------------------

    def _on_write_call(self, call, message):
        """Record a memory write call; its knowledge path arrives with the result."""
        if call["tool"] not in WRITE_TOOLS:
            return
        data = call["input"] if isinstance(call["input"], dict) else {}
        title = data.get("title") if isinstance(data.get("title"), str) else ""
        record_id = data.get("id") if isinstance(data.get("id"), str) else None
        if call["tool"] == "memory_supersede":
            record_id = None
        record = {
            "source": self.label,
            "session": os.path.basename(self.path),
            "seq": message.seq,
            "index": message.index,
            "tool": call["tool"],
            "title": title,
            "id": record_id,
            "path": None,
            "type": record_type(title) if title else "other",
        }
        self.writes.append(record)
        self.pending_writes[call["id"]] = record

    def _finish_write(self, call, text):
        """Attach the knowledge path (and any echoed id) from a write result."""
        record = self.pending_writes.pop(call["id"], None)
        if record is None:
            return
        match = KNOWLEDGE_PATH_RE.search(text)
        if match:
            record["path"] = match.group(0)

    @staticmethod
    def _is_self_echo(hit, recent_writes):
        """True when the hit is the lead's own record written in the previous few messages."""
        title = normalize_title(hit["title"])
        for write in recent_writes:
            if write["id"] and write["id"].lower() == hit["id"]:
                return True
            if title and write["title"] and normalize_title(write["title"]) == title:
                return True
        return False


def looks_like_message(line, head=300):
    """Cheap pre-check for a user/assistant record, so huge non-message lines are not parsed.

    The record's own ``type`` may sit far into the line (a thinking block can
    precede it), but the wrapped message's ``role`` is always near the start.
    """
    probe = line[:head].replace(" ", "")
    return '"role":"user"' in probe or '"role":"assistant"' in probe


def scan_jsonl(path, label, knowledge_by_title):
    """Stream one Claude Code JSONL transcript (one session) and return its Scanner."""
    scan = Scanner(label, path.replace("\\", "/"), "claude-jsonl", knowledge_by_title)
    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            scan.lines += 1
            if not looks_like_message(line):
                continue
            try:
                record = json.loads(line)
            except ValueError:
                scan.skipped += 1
                continue
            record_type_name = record.get("type")
            if record_type_name not in ("user", "assistant"):
                continue
            message = record.get("message")
            if not isinstance(message, dict):
                scan.skipped += 1
                continue
            scan.feed(scan.build_message(message.get("content"), record_type_name, scan.lines - 1))
    return scan


def scan_inapp(path, label, knowledge_by_title):
    """Scan the in-app lead transcript (OpenAI-style messages) and return its Scanner."""
    scan = Scanner(label, path.replace("\\", "/"), "inapp", knowledge_by_title)
    with open(path, encoding="utf-8", errors="replace") as handle:
        try:
            data = json.load(handle)
        except ValueError:
            scan.skipped += 1
            scan.lines = 1
            return scan
    transcript = data.get("transcript") if isinstance(data, dict) else None
    messages = transcript.get("messages") if isinstance(transcript, dict) else None
    if not isinstance(messages, list):
        scan.skipped += 1
        return scan
    for index, raw in enumerate(messages):
        scan.lines += 1
        if not isinstance(raw, dict):
            scan.skipped += 1
            continue
        message = scan.build_inapp_message(raw, index)
        if message.role not in ("user", "assistant", "tool"):
            continue
        scan.feed(message)
    return scan


# --------------------------------------------------------------------------
# metrics
# --------------------------------------------------------------------------


def rate(part, whole):
    """Return ``part`` as a share of ``whole``, rounded, or 0.0 when the whole is empty."""
    return round(part / whole, 4) if whole else 0.0


def median(values):
    """Return the median of a list of numbers, or None when it is empty."""
    if not values:
        return None
    ordered = sorted(values)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[middle]
    return (ordered[middle - 1] + ordered[middle]) / 2


def ordered_scans(scans):
    """Order the scanned sources oldest first, so cross-session gaps are meaningful."""
    def mtime(scan):
        try:
            return os.path.getmtime(scan.path)
        except OSError:
            return 0.0

    return sorted(scans, key=lambda scan: (mtime(scan), scan.path))


def hit_use_table(hits, key):
    """Group hits by a key function and return counts plus the used share per group."""
    totals = Counter()
    used = Counter()
    for hit in hits:
        bucket = key(hit)
        totals[bucket] += 1
        if hit["used"]:
            used[bucket] += 1
    table = {}
    for bucket in sorted(totals):
        table[bucket] = {
            "hits": totals[bucket],
            "used": used[bucket],
            "rate": rate(used[bucket], totals[bucket]),
        }
    return table


def rank_bucket(hit):
    """Bucket a hit's rank as ``1-3`` or ``4+``."""
    return "1-3" if hit["rank"] <= 3 else "4+"


def written_reread(scans):
    """Measure which written records are recalled again later, and whether that re-hit is used."""
    ordered = ordered_scans(scans)
    order_of = {id(scan): position for position, scan in enumerate(ordered)}
    hits_by_title = defaultdict(list)
    hits_by_id = defaultdict(list)
    for scan in ordered:
        position = order_of[id(scan)]
        for event in scan.events:
            for hit in event["hits"]:
                record = (position, event["seq"], hit["used"], scan)
                hits_by_title[normalize_title(hit["title"])].append(record)
                hits_by_id[hit["id"]].append(record)
    records = []
    for scan in ordered:
        position = order_of[id(scan)]
        for write in scan.writes:
            occurrences = []
            if write["id"]:
                occurrences.extend(hits_by_id.get(write["id"].lower(), ()))
            if write["title"]:
                occurrences.extend(hits_by_title.get(normalize_title(write["title"]), ()))
            later = []
            for occurrence in occurrences:
                hit_position, hit_seq, used, _ = occurrence
                if hit_position > position:
                    later.append((hit_position - position, 0, used, "later-session"))
                elif hit_position == position and hit_seq >= write["seq"] + SAME_SESSION_REREAD_GAP:
                    later.append((0, hit_seq - write["seq"], used, "same-session"))
            records.append(
                {
                    "source": write["source"],
                    "session": write["session"],
                    "tool": write["tool"],
                    "title": write["title"],
                    "type": write["type"],
                    "reread": bool(later),
                    "reread_used": any(item[2] for item in later),
                    "kind": later[0][3] if later else None,
                    "gap_sessions": later[0][0] if later and later[0][3] == "later-session" else None,
                    "gap_messages": later[0][1] if later and later[0][3] == "same-session" else None,
                }
            )
    reread = [record for record in records if record["reread"]]
    return {
        "records_written": len(records),
        "ever_reread": len(reread),
        "rate": rate(len(reread), len(records)),
        "reread_any_used": sum(1 for record in reread if record["reread_used"]),
        "reread_any_used_rate": rate(
            sum(1 for record in reread if record["reread_used"]), len(reread)
        ),
        "same_session_rereads": sum(1 for record in reread if record["kind"] == "same-session"),
        "later_session_rereads": sum(1 for record in reread if record["kind"] == "later-session"),
        "median_messages_to_first_reread": median(
            [record["gap_messages"] for record in reread if record["gap_messages"] is not None]
        ),
        "median_sessions_to_first_reread": median(
            [record["gap_sessions"] for record in reread if record["gap_sessions"] is not None]
        ),
        "records": records,
    }


def never_recalled(knowledge, scans):
    """Count the live knowledge records that never appear as a hit in any transcript."""
    recalled_titles = set()
    for scan in scans:
        for event in scan.events:
            for hit in event["hits"]:
                recalled_titles.add(normalize_title(hit["title"]))
    live = [record for record in knowledge["records"] if record["live"]]
    totals = Counter()
    missing = Counter()
    absent = []
    for record in live:
        totals[record["type"]] += 1
        if normalize_title(record["title"]) in recalled_titles:
            continue
        missing[record["type"]] += 1
        absent.append(record["path"])
    by_type = {}
    for record_type_name in sorted(totals):
        by_type[record_type_name] = {
            "live": totals[record_type_name],
            "never_recalled": missing[record_type_name],
            "rate": rate(missing[record_type_name], totals[record_type_name]),
        }
    return {
        "knowledge_files": len(knowledge["records"]),
        "live_records": len(live),
        "never_recalled": sum(missing.values()),
        "rate": rate(sum(missing.values()), len(live)),
        "by_type": by_type,
        "examples": sorted(absent)[:20],
    }


def build_report(scans, knowledge, args):
    """Aggregate every scanner into the metrics document that step 2 reads."""
    events = [event for scan in scans for event in scan.events]
    hits = [hit for event in events for hit in event["hits"]]
    usable = [hit for hit in hits if not hit["self_echo"]]
    used = [hit for hit in usable if hit["used"]]
    with_hits = [event for event in events if any(not hit["self_echo"] for hit in event["hits"])]
    any_used = [
        event
        for event in with_hits
        if any(hit["used"] for hit in event["hits"] if not hit["self_echo"])
    ]
    writes = [write for scan in scans for write in scan.writes]
    comparisons = [entry for scan in scans for entry in scan.comparisons]
    by_tool = Counter(entry["tool"] for entry in comparisons)
    used_by_tool = Counter(entry["tool"] for entry in comparisons if entry["used"])
    sessions = []
    for scan in ordered_scans(scans):
        sessions.append(
            {
                "source": scan.label,
                "session": os.path.basename(scan.path),
                "path": scan.path,
                "kind": scan.kind,
                "sessions": 1,
                "lines": scan.lines,
                "messages": scan.messages,
                "skipped": scan.skipped,
                "recall_events": len(scan.events),
                "recall_answer_chars": scan.answer_chars,
            }
        )
    reread = written_reread(scans)
    return {
        "plan": "TEST: how much does curated memory change the lead's decisions? (measure only)",
        "seed": args.seed,
        "method": {
            "recall_event": "one memory_search call, or one RECALLED CONTEXT block from plan_create",
            "hit_used": (
                "a later assistant text or tool_use input of the same session repeats the hit's uuid, "
                "its first 8 characters, its knowledge file path, or its title without the typed prefix"
            ),
            "self_echo": (
                "a hit written by the lead itself within the previous %d messages is not counted"
                % SELF_ECHO_WINDOW
            ),
            "written_reread": (
                "a written record appears as a hit in a later session, or later in the same session "
                "at least %d messages on" % SAME_SESSION_REREAD_GAP
            ),
            "never_recalled": (
                "live knowledge files (status not superseded) whose title never appears in any hit list; "
                "titles are matched after dropping the typed prefix"
            ),
            "comparison_used": (
                "a later lead message repeats a worker id, a worker #seq reference, or a quoted line "
                "(25+ characters) from the answer"
            ),
            "cost": "recall answer characters; the token proxy is characters / 4",
        },
        "sources": {
            "claude_dirs": list(args.claude_dirs),
            "inapp": args.inapp,
            "knowledge_dirs": list(args.knowledge),
            "files": sessions,
            "totals": {
                "sources": len(scans),
                "lines": sum(scan.lines for scan in scans),
                "messages": sum(scan.messages for scan in scans),
                "skipped_lines": sum(scan.skipped for scan in scans),
            },
        },
        "recall_events": {
            "total": len(events),
            "by_kind": {
                "explicit": sum(1 for event in events if event["kind"] == "explicit"),
                "auto": sum(1 for event in events if event["kind"] == "auto"),
            },
            "by_project": dict(sorted(Counter(event["source"] for event in events).items())),
            "by_project_kind": {
                "%s/%s" % (source, kind): count
                for (source, kind), count in sorted(
                    Counter((event["source"], event["kind"]) for event in events).items()
                )
            },
            "with_hits": len(with_hits),
            "zero_hit": len(events) - len(with_hits),
        },
        "hits": {
            "total": len(hits),
            "self_echo": len(hits) - len(usable),
            "counted": len(usable),
            "distinct_ids": len({hit["id"] for hit in hits}),
            "distinct_titles": len({normalize_title(hit["title"]) for hit in hits}),
            "mean_per_event": round(len(hits) / len(events), 2) if events else 0.0,
        },
        "hit_use": {
            "used": len(used),
            "rate": rate(len(used), len(usable)),
            "by_event_kind": by_event_kind(events),
            "by_type": hit_use_table(usable, lambda hit: hit["type"]),
            "by_rank": hit_use_table(usable, rank_bucket),
            "by_project": hit_use_table(
                [dict(hit, source=source) for source, hit in with_source(events)],
                lambda hit: hit["source"],
            ),
        },
        "events_with_any_used_hit": {
            "count": len(any_used),
            "denominator": len(with_hits),
            "rate": rate(len(any_used), len(with_hits)),
            "by_event_kind": {
                kind: {
                    "events": sum(1 for event in with_hits if event["kind"] == kind),
                    "with_used_hit": sum(1 for event in any_used if event["kind"] == kind),
                    "rate": rate(
                        sum(1 for event in any_used if event["kind"] == kind),
                        sum(1 for event in with_hits if event["kind"] == kind),
                    ),
                }
                for kind in ("explicit", "auto")
            },
        },
        "writes": {
            "total": len(writes),
            "by_tool": dict(sorted(Counter(write["tool"] for write in writes).items())),
            "by_type": dict(sorted(Counter(write["type"] for write in writes).items())),
        },
        "written_reread": reread,
        "never_recalled_records": never_recalled(knowledge, scans),
        "comparison": {
            "total_calls": len(comparisons),
            "tools": {
                tool: {
                    "calls": by_tool.get(tool, 0),
                    "used": used_by_tool.get(tool, 0),
                    "rate": rate(used_by_tool.get(tool, 0), by_tool.get(tool, 0)),
                }
                for tool in ("session_search", "history_query")
            },
        },
        "cost": {
            "recall_answer_chars": sum(scan.answer_chars for scan in scans),
            "approx_tokens": int(sum(scan.answer_chars for scan in scans) / 4),
            "per_session": [
                {
                    "source": scan.label,
                    "session": os.path.basename(scan.path),
                    "recall_events": len(scan.events),
                    "answer_chars": scan.answer_chars,
                    "approx_tokens": int(scan.answer_chars / 4),
                }
                for scan in scans
            ],
        },
    }


def with_source(events):
    """Yield ``(source, hit)`` pairs for every hit, so tables can group by project."""
    for event in events:
        for hit in event["hits"]:
            if hit["self_echo"]:
                continue
            yield event["source"], hit


def by_event_kind(events):
    """Return hit counts and used shares grouped by the kind of recall event."""
    table = {}
    for kind in ("explicit", "auto"):
        hits = [hit for event in events if event["kind"] == kind for hit in event["hits"] if not hit["self_echo"]]
        used = [hit for hit in hits if hit["used"]]
        table[kind] = {"hits": len(hits), "used": len(used), "rate": rate(len(used), len(hits))}
    return table


# --------------------------------------------------------------------------
# judging sample
# --------------------------------------------------------------------------


def event_key(event):
    """Return the stable identity of a recall event, used to sort and dedupe the sample."""
    return (event["source"], event["session"], event["seq"])


def pick_stratified(pool, count, rng):
    """Pick ``count`` events from ``pool``, spread over its projects by their share."""
    groups = defaultdict(list)
    for event in pool:
        groups[event["source"]].append(event)
    names = sorted(groups)
    total = len(pool)
    if not total or count <= 0:
        return []
    quota = {}
    remainders = []
    for name in names:
        exact = count * len(groups[name]) / total
        quota[name] = int(exact)
        remainders.append((-(exact - quota[name]), name))
    assigned = sum(quota.values())
    remainders.sort()
    position = 0
    while assigned < count and remainders:
        name = remainders[position % len(remainders)][1]
        if quota[name] < len(groups[name]):
            quota[name] += 1
            assigned += 1
        position += 1
        if position > len(remainders) * count:
            break
    picked = []
    for name in names:
        take = min(quota[name], len(groups[name]))
        if take:
            picked.extend(rng.sample(groups[name], take))
    return picked


def draw_sample(events, size, seed):
    """Draw the fixed judging sample: about half explicit, about half auto, across projects."""
    rng = random.Random(seed)
    candidates = sorted((event for event in events if event["hits"]), key=event_key)
    pools = {
        "explicit": [event for event in candidates if event["kind"] == "explicit"],
        "auto": [event for event in candidates if event["kind"] == "auto"],
    }
    chosen = []
    for kind, target in (("explicit", size // 2), ("auto", size - size // 2)):
        chosen.extend(pick_stratified(pools[kind], target, rng))
    taken = {event_key(event) for event in chosen}
    leftovers = [event for event in candidates if event_key(event) not in taken]
    shortfall = size - len(chosen)
    if shortfall > 0 and leftovers:
        chosen.extend(rng.sample(leftovers, min(shortfall, len(leftovers))))
    return sorted(chosen, key=event_key)


def sample_record(event):
    """Build one judging-sample object from a recall event."""
    return {
        "source": event["source"],
        "session": event["session"],
        "session_file": event["session_file"],
        "message_index": event["index"],
        "message_seq": event["seq"],
        "kind": event["kind"],
        "call": event["call"],
        "answer": event["answer"],
        "preceding_user": event["preceding_user"][:SAMPLE_USER_CAP],
        "next_assistant": event["window"],
        "hits": [
            {
                "id": hit["id"],
                "title": hit["title"],
                "tier": hit["tier"],
                "rank": hit["rank"],
                "type": hit["type"],
                "used": hit["used"],
                "used_by": hit["used_by"],
                "used_at": hit["used_at"],
                "self_echo": hit["self_echo"],
            }
            for hit in event["hits"]
        ],
    }


def write_sample(path, sample):
    """Write the judging sample as one JSON object per line."""
    directory = os.path.dirname(os.path.abspath(path))
    os.makedirs(directory, exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        for event in sample:
            handle.write(json.dumps(sample_record(event), ensure_ascii=False, sort_keys=True) + "\n")


def write_data(path, report):
    """Write the metrics document."""
    directory = os.path.dirname(os.path.abspath(path))
    os.makedirs(directory, exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2, sort_keys=True)
        handle.write("\n")


def print_summary(report, sample_path, data_path, sample_count):
    """Print a one-screen summary of the run."""
    events = report["recall_events"]
    hit_use = report["hit_use"]
    reread = report["written_reread"]
    never = report["never_recalled_records"]
    comparison = report["comparison"]["tools"]
    print("memory-value: %d sources, %d messages, %d skipped lines" % (
        report["sources"]["totals"]["sources"],
        report["sources"]["totals"]["messages"],
        report["sources"]["totals"]["skipped_lines"],
    ))
    print("recall events: %d (explicit %d, auto %d) by project %s" % (
        events["total"], events["by_kind"]["explicit"], events["by_kind"]["auto"],
        events["by_project"],
    ))
    print("hits: %d (distinct ids %d, mean per event %.2f, self-echo %d)" % (
        report["hits"]["total"], report["hits"]["distinct_ids"],
        report["hits"]["mean_per_event"], report["hits"]["self_echo"],
    ))
    print("hit use (mechanical): %d/%d = %.1f%%" % (
        hit_use["used"], report["hits"]["counted"], hit_use["rate"] * 100,
    ))
    print("  by kind: %s" % {
        kind: "%d/%d" % (row["used"], row["hits"]) for kind, row in hit_use["by_event_kind"].items()
    })
    print("  by type: %s" % {
        name: "%.1f%%" % (row["rate"] * 100) for name, row in hit_use["by_type"].items()
    })
    print("  by rank: %s" % {
        name: "%.1f%%" % (row["rate"] * 100) for name, row in hit_use["by_rank"].items()
    })
    print("events with any used hit: %d/%d = %.1f%%" % (
        report["events_with_any_used_hit"]["count"],
        report["events_with_any_used_hit"]["denominator"],
        report["events_with_any_used_hit"]["rate"] * 100,
    ))
    print("writes: %d %s" % (report["writes"]["total"], report["writes"]["by_tool"]))
    print("written records re-read later: %d/%d = %.1f%% (of those, used %d)" % (
        reread["ever_reread"], reread["records_written"], reread["rate"] * 100,
        reread["reread_any_used"],
    ))
    print("live knowledge records never recalled: %d/%d = %.1f%% %s" % (
        never["never_recalled"], never["live_records"], never["rate"] * 100,
        {name: row["never_recalled"] for name, row in never["by_type"].items()},
    ))
    print("session_search: %d calls, %d used (%.1f%%); history_query: %d calls" % (
        comparison["session_search"]["calls"], comparison["session_search"]["used"],
        comparison["session_search"]["rate"] * 100, comparison["history_query"]["calls"],
    ))
    print("recall answer cost: %d chars (~%d tokens)" % (
        report["cost"]["recall_answer_chars"], report["cost"]["approx_tokens"],
    ))
    print("data: %s" % data_path)
    print("sample: %d events -> %s" % (sample_count, sample_path))


def parse_args(argv=None):
    """Parse the command line (all paths are CLI arguments with local defaults)."""
    parser = argparse.ArgumentParser(
        description="Measure how much curated memory changes the lead's decisions (read-only)."
    )
    parser.add_argument("--claude-dirs", nargs="+", default=DEFAULT_CLAUDE_DIRS,
                        help="directories holding the Claude Code JSONL transcripts")
    parser.add_argument("--inapp", default=DEFAULT_INAPP,
                        help="path to the in-app lead transcript (lead.json)")
    parser.add_argument("--knowledge", nargs="+", default=DEFAULT_KNOWLEDGE,
                        help="directories holding the knowledge files")
    parser.add_argument("--out-data", default=DEFAULT_DATA, help="path of the metrics JSON")
    parser.add_argument("--out-sample", default=DEFAULT_SAMPLE, help="path of the judging sample")
    parser.add_argument("--sample", type=int, default=SAMPLE_SIZE, help="sample size (default 40)")
    parser.add_argument("--seed", type=int, default=SEED, help="sample seed (default 20261207)")
    return parser.parse_args(argv)


def main(argv=None):
    """Scan every source, then write the metrics JSON and the judging sample."""
    args = parse_args(argv)
    knowledge = load_knowledge(args.knowledge)
    scans = []
    for directory in args.claude_dirs:
        if not os.path.isdir(directory):
            print("skipping missing transcript directory: %s" % directory, file=sys.stderr)
            continue
        label = project_label(directory)
        for path in sorted(glob.glob(os.path.join(directory, "*.jsonl"))):
            scans.append(scan_jsonl(path, label, knowledge["by_title"]))
    if os.path.isfile(args.inapp):
        scans.append(scan_inapp(args.inapp, "Mnemo-inapp", knowledge["by_title"]))
    else:
        print("skipping missing in-app transcript: %s" % args.inapp, file=sys.stderr)
    report = build_report(scans, knowledge, args)
    sample = draw_sample([event for scan in scans for event in scan.events], args.sample, args.seed)
    write_data(args.out_data, report)
    write_sample(args.out_sample, sample)
    print_summary(report, args.out_sample, args.out_data, len(sample))
    return 0


if __name__ == "__main__":
    sys.exit(main())
