#!/usr/bin/env python3
"""Step through Blueprint apps with `cargo bp <app>` and keep a backlog table.

The no-argument `cargo bp` builds every app in one pass and stops at the first
failure, clearing the published catalog before republishing everything. This
runner walks the same catalog one app at a time instead:

  * each app is built, packed and published through `cargo bp <app>`
  * a failing app is retried once by default (`--retries N` changes that)
  * every attempt's output is kept in a log file
  * a Markdown table and JSON summary are updated after every app

Reports live under `bld/blueprint-backlog/<timestamp>/` and `latest` points at
the most recent run. `--resume` keeps the apps that already packed and retries
only the rest.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import subprocess
import sys
import threading
import time
import tomllib
from pathlib import Path
from typing import Any


REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_REPORT_ROOT = REPO_ROOT / "bld" / "blueprint-backlog"
LATEST_LINK = DEFAULT_REPORT_ROOT / "latest"

# Mirrors BULK_EXCLUDED_APP_NAMES in src/main.rs: the no-argument bulk build
# skips these and asks for an explicit named build.
BULK_EXCLUDED_APPS = {"rustc-min"}

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")

STATUS_LABELS = {
    "pending": "pending",
    "packed": "packed",
    "failed": "failed",
    "publish-failed": "publish-failed",
}


class FatalError(Exception):
    pass


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="bp-backlog.py",
        description=(
            "Run `cargo bp <app>` for each Blueprint app, retry failures, "
            "and write a pack/publish backlog table."
        ),
    )
    parser.add_argument(
        "apps",
        nargs="*",
        help="explicit app names (default: the catalog `cargo bp` builds in bulk)",
    )
    parser.add_argument(
        "--retries",
        type=int,
        default=1,
        metavar="N",
        help="retries after a failed attempt (default: 1; successes always run once)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=0.0,
        metavar="SECONDS",
        help="kill an attempt after this many seconds (default: no timeout)",
    )
    parser.add_argument(
        "--out",
        type=Path,
        metavar="DIR",
        help="report directory (default: bld/blueprint-backlog/<timestamp>)",
    )
    parser.add_argument(
        "--resume",
        metavar="DIR",
        help=(
            "resume a report directory or summary.json; use `latest` for the "
            "most recent run; apps marked packed are kept and skipped"
        ),
    )
    parser.add_argument(
        "--skip",
        action="append",
        default=[],
        metavar="NAMES",
        help="comma-separated app names to leave out of this run",
    )
    parser.add_argument(
        "--include-optional",
        action="store_true",
        help="also include apps.json entries marked optional",
    )
    parser.add_argument(
        "--no-publish",
        action="store_true",
        help="build and pack only (sets TRUEOS_BLUEPRINT_SKIP_APPS_PUBLISH=1)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="print what would run without invoking cargo",
    )
    parser.add_argument(
        "--verbose",
        action="store_true",
        help="stream each cargo bp attempt to the terminal",
    )
    return parser.parse_args(argv)


def load_catalog(root: Path, include_optional: bool) -> list[str]:
    registry_path = root / "apps.json"
    try:
        registry = json.loads(registry_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise FatalError(f"failed to read {registry_path}: {exc}") from exc

    entries = registry.get("apps")
    if not isinstance(entries, list):
        raise FatalError(f"invalid registry {registry_path}: missing `apps` list")

    examples = load_bulk_examples(root / "Cargo.toml")
    packages: list[str] = []
    for entry in entries:
        if isinstance(entry, str):
            name, optional = entry, False
        elif isinstance(entry, dict) and isinstance(entry.get("name"), str):
            name = entry["name"]
            optional = bool(entry.get("optional", False))
        else:
            raise FatalError(f"invalid entry in {registry_path}: {entry!r}")
        if optional and not include_optional:
            continue
        if not include_optional and name in BULK_EXCLUDED_APPS:
            continue
        packages.append(name)

    # Match the no-argument bulk build: examples first, then packages sorted
    # by name (package_app_specs sorts them).
    ordered: list[str] = []
    seen: set[str] = set()
    for name in [*examples, *sorted(packages)]:
        if name not in seen:
            seen.add(name)
            ordered.append(name)
    return ordered


def load_bulk_examples(manifest: Path) -> list[str]:
    if not manifest.is_file():
        return []
    try:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return []
    examples = data.get("example", [])
    if not isinstance(examples, list):
        return []
    return [
        example["name"]
        for example in examples
        if isinstance(example, dict) and isinstance(example.get("name"), str)
    ]


def publish_is_enabled(args: argparse.Namespace) -> bool:
    if args.no_publish:
        return False
    value = os.environ.get("TRUEOS_BLUEPRINT_SKIP_APPS_PUBLISH")
    return value is None or value == "" or value in {"0", "false", "FALSE"}


def resolve_report_dir(args: argparse.Namespace) -> tuple[Path, Path | None]:
    resume_dir: Path | None = None
    if args.resume:
        resume_path = Path(args.resume)
        if args.resume == "latest":
            resume_path = LATEST_LINK
        resume_path = resume_path.expanduser().resolve()
        if resume_path.is_file():
            resume_path = resume_path.parent
        if not resume_path.is_dir():
            raise FatalError(f"resume directory does not exist: {resume_path}")
        resume_dir = resume_path

    if args.out:
        report_dir = args.out.expanduser().resolve()
    elif resume_dir is not None:
        report_dir = resume_dir
    else:
        stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H-%M-%SZ")
        report_dir = DEFAULT_REPORT_ROOT / stamp
    return report_dir, resume_dir


def load_resume_summary(
    resume_dir: Path | None,
) -> tuple[dict[str, dict[str, Any]], str | None]:
    if resume_dir is None:
        return {}, None
    summary = resume_dir / "summary.json"
    if not summary.is_file():
        raise FatalError(f"missing {summary}; cannot resume")
    try:
        data = json.loads(summary.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise FatalError(f"failed to read {summary}: {exc}") from exc
    records: dict[str, dict[str, Any]] = {}
    for record in data.get("apps", []):
        if isinstance(record, dict) and isinstance(record.get("app"), str):
            records[record["app"]] = record
    started_at = data.get("started_at")
    return records, started_at if isinstance(started_at, str) else None


def update_latest_link(report_dir: Path) -> None:
    try:
        DEFAULT_REPORT_ROOT.mkdir(parents=True, exist_ok=True)
        if LATEST_LINK.is_symlink() or LATEST_LINK.exists():
            if LATEST_LINK.is_dir() and not LATEST_LINK.is_symlink():
                return
        tmp = DEFAULT_REPORT_ROOT / f".latest-{os.getpid()}"
        if tmp.is_symlink() or tmp.exists():
            tmp.unlink()
        os.symlink(str(report_dir.resolve()), tmp)
        os.replace(tmp, LATEST_LINK)
    except OSError:
        # The summary files are the source of truth; a missing convenience
        # symlink should not fail an otherwise complete run.
        pass


def safe_log_stem(app: str) -> str:
    return re.sub(r"[^A-Za-z0-9_.-]", "_", app)


def format_duration(seconds: float) -> str:
    if seconds < 60:
        return f"{seconds:.1f}s"
    minutes, rest = divmod(int(round(seconds)), 60)
    if minutes < 60:
        return f"{minutes}m{rest:02d}s"
    hours, minutes = divmod(minutes, 60)
    return f"{hours}h{minutes:02d}m"


def extract_error(log_text: str) -> str:
    blueprint: list[str] = []
    compiler: list[str] = []
    other: list[str] = []
    for raw in log_text.splitlines():
        line = ANSI_RE.sub("", raw).strip()
        if not line:
            continue
        if line.startswith("trueos-blueprint:"):
            blueprint.append(line)
        elif line.startswith("error["):
            compiler.append(line)
        elif line.startswith(("error:", "Caused by:", "panicked at")):
            other.append(line)

    # `main` prints the final error with a `trueos-blueprint:` prefix, so the
    # last such line is the real failure. When cargo hides a compiler diagnostic
    # behind a generic `cargo ... failed with status` wrapper, prefer the first
    # code-carrying diagnostic instead.
    final_blueprint = blueprint[-1] if blueprint else ""
    generic_wrapper = (
        final_blueprint.startswith("trueos-blueprint: cargo ")
        and "failed with status" in final_blueprint
    ) or final_blueprint.startswith(
        "trueos-blueprint: process didn't exit successfully"
    )
    if final_blueprint and not generic_wrapper:
        return final_blueprint[:160]
    if compiler:
        return compiler[0][:160]
    specific_other = [
        line for line in other if not line.startswith("error: could not compile")
    ]
    if specific_other:
        return specific_other[-1][:160]
    if other:
        return other[-1][:160]
    return final_blueprint[:160]


def classify_result(
    returncode: int,
    log_text: str,
    timed_out: bool,
    timeout: float,
    publish_enabled: bool,
) -> tuple[str, str]:
    if timed_out:
        return "failed", f"timed out after {timeout:g}s"
    if returncode == 0:
        if publish_enabled:
            return "packed", "published"
        return "packed", "packed (publish skipped)"
    error = extract_error(log_text)
    if "trueos-blueprint: publishing" in ANSI_RE.sub("", log_text):
        return "publish-failed", error or "pack failed"
    return "failed", error or f"cargo bp exited with status {returncode}"


def run_attempt(
    app: str,
    attempt: int,
    log_path: Path,
    args: argparse.Namespace,
    publish_enabled: bool,
) -> tuple[str, str, float, bool, int]:
    command = ["cargo", "bp", app]
    env = os.environ.copy()
    if not publish_enabled:
        env["TRUEOS_BLUEPRINT_SKIP_APPS_PUBLISH"] = "1"

    if args.verbose:
        print(f"    attempt {attempt}: {' '.join(command)}")

    started = time.monotonic()
    log_path.parent.mkdir(parents=True, exist_ok=True)
    timed_out = False
    process: subprocess.Popen[str] | None = None
    timer: threading.Timer | None = None
    try:
        process = subprocess.Popen(
            command,
            cwd=REPO_ROOT,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            bufsize=1,
            start_new_session=True,
        )

        if args.timeout > 0:
            def on_timeout() -> None:
                nonlocal timed_out
                if process is not None and process.poll() is None:
                    timed_out = True
                    try:
                        os.killpg(process.pid, 9)
                    except ProcessLookupError:
                        pass

            timer = threading.Timer(args.timeout, on_timeout)
            timer.daemon = True
            timer.start()

        chunks: list[str] = []
        assert process.stdout is not None
        with log_path.open("w", encoding="utf-8") as log:
            for line in process.stdout:
                chunks.append(line)
                log.write(line)
                log.flush()
                if args.verbose:
                    print(f"    {line.rstrip()}", flush=True)
        returncode = process.wait()
    except KeyboardInterrupt:
        if process is not None and process.poll() is None:
            try:
                os.killpg(process.pid, 9)
            except ProcessLookupError:
                pass
            process.wait()
        raise
    finally:
        if timer is not None:
            timer.cancel()

    duration = time.monotonic() - started
    log_text = "".join(chunks)
    status, note = classify_result(
        returncode, log_text, timed_out, args.timeout, publish_enabled
    )
    return status, note, duration, timed_out, returncode


def markdown_escape(value: str) -> str:
    return value.replace("|", "\\|").replace("\n", " ").strip()


def write_report(
    report_dir: Path,
    order: list[str],
    records: dict[str, dict[str, Any]],
    meta: dict[str, Any],
) -> None:
    report_dir.mkdir(parents=True, exist_ok=True)
    logs_dir = report_dir / "logs"
    logs_dir.mkdir(parents=True, exist_ok=True)

    apps = [records[name] for name in order if name in records]
    counts = {status: 0 for status in STATUS_LABELS}
    for record in apps:
        counts[record.get("status", "pending")] = (
            counts.get(record.get("status", "pending"), 0) + 1
        )

    payload = {
        **meta,
        "updated_at": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "counts": counts,
        "apps": apps,
    }
    json_tmp = report_dir / "summary.json.tmp"
    json_tmp.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    os.replace(json_tmp, report_dir / "summary.json")

    lines = [
        f"# Blueprint backlog — {meta['started_at']}",
        "",
        f"Run: `cargo bp <app>` · retries: {meta['retries']} · "
        f"publish: {'on' if meta['publish_enabled'] else 'off'}",
        "",
        "| App | Result | Attempts | Duration | Notes |",
        "| --- | --- | ---: | ---: | --- |",
    ]
    for record in apps:
        status = record.get("status", "pending")
        notes = record.get("note", "")
        log_rel = record.get("log", "")
        if log_rel and status in {"failed", "publish-failed"}:
            notes = f"{notes} ([log]({log_rel}))" if notes else f"[log]({log_rel})"
        lines.append(
            "| {app} | {status} | {attempts} | {duration} | {notes} |".format(
                app=markdown_escape(record["app"]),
                status=status,
                attempts=record.get("attempts", 0),
                duration=format_duration(float(record.get("duration_seconds", 0.0))),
                notes=markdown_escape(notes),
            )
        )
    failed = [
        record["app"]
        for record in apps
        if record.get("status") in {"failed", "publish-failed"}
    ]
    lines.extend(
        [
            "",
            "Packed {packed} · Failed {failed} · Publish failed {publish_failed} · "
            "Pending {pending}".format(
                packed=counts.get("packed", 0),
                failed=counts.get("failed", 0),
                publish_failed=counts.get("publish-failed", 0),
                pending=counts.get("pending", 0),
            ),
        ]
    )
    if failed:
        lines.append("")
        lines.append("Not packed: " + ", ".join(f"`{name}`" for name in failed))
    md_tmp = report_dir / "summary.md.tmp"
    md_tmp.write_text("\n".join(lines) + "\n", encoding="utf-8")
    os.replace(md_tmp, report_dir / "summary.md")
    update_latest_link(report_dir)


def print_table(order: list[str], records: dict[str, dict[str, Any]]) -> None:
    apps = [records[name] for name in order if name in records]
    headers = ("APP", "RESULT", "TRY", "TIME", "NOTE")
    rows = [
        (
            record["app"],
            record.get("status", "pending"),
            str(record.get("attempts", 0)),
            format_duration(float(record.get("duration_seconds", 0.0))),
            record.get("note", ""),
        )
        for record in apps
    ]
    widths = [
        max(len(headers[i]), *(len(row[i]) for row in rows)) if rows else len(headers[i])
        for i in range(len(headers))
    ]

    def emit(row: tuple[str, ...]) -> None:
        print(
            "  ".join(
                cell.ljust(widths[i]) if i != 2 else cell.rjust(widths[i])
                for i, cell in enumerate(row)
            ).rstrip()
        )

    emit(headers)
    emit(tuple("-" * width for width in widths))
    for row in rows:
        emit(row)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.retries < 0:
        print("bp-backlog.py: --retries must be zero or positive", file=sys.stderr)
        return 2
    if args.timeout < 0:
        print("bp-backlog.py: --timeout must be zero or positive", file=sys.stderr)
        return 2

    try:
        report_dir, resume_dir = resolve_report_dir(args)
        prior, prior_started_at = load_resume_summary(resume_dir)
        catalog = load_catalog(REPO_ROOT, args.include_optional)
    except FatalError as exc:
        print(f"bp-backlog.py: {exc}", file=sys.stderr)
        return 2

    skipped = {
        name.strip()
        for group in args.skip
        for name in group.split(",")
        if name.strip()
    }
    selected = list(args.apps) if args.apps else list(catalog)
    selected = [name for name in selected if name not in skipped]

    records: dict[str, dict[str, Any]] = {
        name: dict(old) for name, old in prior.items()
    }
    for name in selected:
        if name not in records:
            records[name] = {
                "app": name,
                "status": "pending",
                "attempts": 0,
                "duration_seconds": 0.0,
                "note": "",
                "log": "",
                "attempt_logs": [],
            }

    order: list[str] = []
    for name in catalog:
        if name in records:
            order.append(name)
    for name in [*selected, *records.keys()]:
        if name in records and name not in order:
            order.append(name)

    publish_enabled = publish_is_enabled(args)
    started = dt.datetime.now(dt.timezone.utc)
    meta = {
        "started_at": prior_started_at or started.isoformat(timespec="seconds"),
        "repo": str(REPO_ROOT),
        "retries": args.retries,
        "timeout_seconds": args.timeout,
        "publish_enabled": publish_enabled,
        "command": "cargo bp <app>",
    }

    if args.dry_run:
        for index, name in enumerate(selected, 1):
            old = records[name]
            if args.resume and old.get("status") == "packed":
                print(f"{index:>3}/{len(selected)}  {name}: skipped (already packed)")
            else:
                print(f"{index:>3}/{len(selected)}  cargo bp {name}")
        return 0

    report_dir.mkdir(parents=True, exist_ok=True)
    logs_dir = report_dir / "logs"
    logs_dir.mkdir(parents=True, exist_ok=True)
    write_report(report_dir, order, records, meta)

    total = len(selected)
    failures = 0
    interrupted = False
    run_started = time.monotonic()
    try:
        for index, name in enumerate(selected, 1):
            record = records[name]
            if args.resume and record.get("status") == "packed":
                record["carried_over"] = True
                print(f"[{index:>2}/{total}] {name} ... packed (kept from previous run)")
                continue

            attempts_allowed = 1 + args.retries
            attempt_logs: list[str] = []
            total_duration = 0.0
            final_status = "failed"
            final_note = "not attempted"
            used_attempts = 0

            for attempt in range(1, attempts_allowed + 1):
                used_attempts = attempt
                log_path = logs_dir / f"{safe_log_stem(name)}-attempt{attempt}.log"
                log_rel = log_path.relative_to(report_dir).as_posix()
                attempt_logs.append(log_rel)

                if args.verbose:
                    print(f"[{index:>2}/{total}] {name} attempt {attempt}/{attempts_allowed} ...", flush=True)
                else:
                    print(
                        f"[{index:>2}/{total}] {name} ... ",
                        end="",
                        flush=True,
                    )
                try:
                    status, note, duration, _, _ = run_attempt(
                        name, attempt, log_path, args, publish_enabled
                    )
                except KeyboardInterrupt:
                    interrupted = True
                    final_status = "failed"
                    final_note = "interrupted"
                    if not args.verbose:
                        print("interrupted")
                    break

                total_duration += duration
                final_status, final_note = status, note

                if status == "packed":
                    if args.verbose:
                        print(f"[{index:>2}/{total}] {name} ... {note} in {format_duration(duration)} (attempt {attempt})")
                    else:
                        print(f"{note} in {format_duration(duration)} (attempt {attempt})")
                    break

                if args.verbose:
                    print(f"[{index:>2}/{total}] {name} ... {status}: {note} in {format_duration(duration)} (attempt {attempt})")
                else:
                    suffix = ""
                    if attempt < attempts_allowed:
                        suffix = ", retrying"
                        print(f"{status} in {format_duration(duration)} (attempt {attempt}){suffix}")
                    else:
                        print(f"{status} in {format_duration(duration)} (attempt {attempt})")

            record.update(
                {
                    "status": final_status,
                    "attempts": used_attempts,
                    "duration_seconds": round(total_duration, 2),
                    "note": final_note,
                    "log": attempt_logs[-1] if attempt_logs else "",
                    "attempt_logs": attempt_logs,
                }
            )
            record.pop("carried_over", None)
            if final_status != "packed":
                failures += 1
            write_report(report_dir, order, records, meta)
            if interrupted:
                break
    finally:
        write_report(report_dir, order, records, meta)

    elapsed = time.monotonic() - run_started
    print()
    print_table(order, records)
    packed = sum(1 for r in records.values() if r.get("status") == "packed")
    failed = [
        r["app"]
        for r in (records[name] for name in order)
        if r.get("status") in {"failed", "publish-failed"}
    ]
    pending = [
        r["app"]
        for r in (records[name] for name in order)
        if r.get("status") == "pending"
    ]
    print()
    print(
        f"Packed {packed}/{len(order)} · Not packed {len(failed)} · "
        f"Pending {len(pending)} · Elapsed {format_duration(elapsed)}"
    )
    if failed:
        print("Not packed: " + ", ".join(failed))
    print(f"Report: {report_dir / 'summary.md'}")
    print(f"Latest: {LATEST_LINK / 'summary.md'}")

    if interrupted:
        return 130
    return 1 if failures or pending else 0


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except FatalError as exc:
        print(f"bp-backlog.py: {exc}", file=sys.stderr)
        raise SystemExit(2)
