#!/usr/bin/env python3
"""Prepare, dispatch once, and verify the two protected ARM64 E3 cursor pilots.

Stage version 3 pins the guest Windows build and update revision (``windowsBuild``,
for example ``26100.9974``). The guest worker signs the build it observed into its
readiness receipt and result. The installer and every console phase report it. Each
must equal the stage pin before a pilot can verify.
"""

import argparse
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import stat
import sys
from types import SimpleNamespace
from uuid import UUID

import e3_hardware_batch_host as broker
from e3_courier import parse_route
import e3_qmp as qmp


PROFILES = {
    "baseline-1": ("baseline", 1, 55231, 54231, "cursor-repeat-baseline-1"),
    "guarded-smoke-2": ("guarded-smoke", 2, 55232, 54232, "cursor-repeat-guarded-smoke-2"),
}
STAGE_VERSION = 3
STAGE_FIELDS = {
    "version", "guestUuid", "launcherPid", "bundle", "disk", "socket", "socketDevice",
    "socketInode", "operatorRoute", "rawMouseDeviceSha256", "artifacts", "runs", "windowsBuild",
}
ARTIFACTS = {"bootstrap": 128 * 1024, "archive": 96 * 1024**2, "e3Archive": 96 * 1024**2}
MAX_RECORD = 65_536
MAX_STAGE = 32_768
MAX_TRANSCRIPT = MAX_RECORD * 12
MAX_INSTALLER = 2 * 1024**2
CHILDREN = ["events", "observer", "control", "sink"]
TRIAL_FIELDS = ("sessionNonce", "runNonce", "leaseNonce", "phase", "trial", "challenge", "delta")


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def valid_hash(value):
    return type(value) is str and re.fullmatch(r"[0-9a-f]{64}", value)


def valid_build(value):
    """Exact CurrentBuildNumber.UBR of a supported Windows 11 guest, such as 26100.9974."""
    return (type(value) is str and re.fullmatch(r"[1-9][0-9]{4}\.(0|[1-9][0-9]{0,8})", value) is not None
            and int(value.split(".")[0]) >= 26100)


def canonical(value):
    return qmp.canonical(value).encode("ascii")


def object_json(raw):
    def exact(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), "duplicate JSON field")
        return result

    def invalid(_value):
        raise ValueError("non-finite JSON value")

    record = json.loads(raw, object_pairs_hook=exact, parse_constant=invalid)
    require(type(record) is dict, "expected a JSON object")
    return record


def current_file(path, cap, pin=None, *, private=True, contents=True):
    path = Path(path)
    require(path.is_absolute() and path.resolve(strict=True) == path, "file path must be absolute and physical")
    if private:
        qmp.private_path(path, False)
    require(pin is None or valid_hash(pin), "invalid independent SHA-256 pin")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        initial = os.fstat(stream.fileno())
        require(stat.S_ISREG(initial.st_mode) and initial.st_nlink == 1 and 0 < initial.st_size <= cap,
                "file is empty, nonregular, linked or oversized")
        digest = hashlib.sha256()
        chunks = []
        for offset in range(0, initial.st_size, MAX_RECORD):
            length = min(MAX_RECORD, initial.st_size - offset)
            chunk = stream.read(length)
            require(len(chunk) == length, "file was truncated during read")
            digest.update(chunk)
            if contents:
                chunks.append(chunk)
        final = os.fstat(stream.fileno())
        path_stat = path.stat(follow_symlinks=False)
        require(not stream.read(1) and all(
            getattr(initial, key) == getattr(final, key) == getattr(path_stat, key)
            for key in ("st_dev", "st_ino", "st_size", "st_mtime_ns", "st_ctime_ns")
        ), "file changed during read")
    require(pin is None or hmac.compare_digest(digest.hexdigest(), pin), "file SHA-256 differs from its independent pin")
    return b"".join(chunks)


def commit_file(path, value):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as output:
        output.write(value)
        output.flush()
        os.fsync(output.fileno())
    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def structure(stage):
    require(set(stage) == STAGE_FIELDS and type(stage["version"]) is int and stage["version"] == STAGE_VERSION,
            "unexpected protected stage manifest")
    require(valid_build(stage["windowsBuild"]), "invalid pinned Windows servicing build")
    require(type(stage["artifacts"]) is dict and set(stage["artifacts"]) == set(ARTIFACTS),
            "expected exactly the protected bootstrap and both archives")
    require(type(stage["runs"]) is dict and set(stage["runs"]) == set(PROFILES)
            and len(set(stage["runs"].values())) == 2,
            "expected two distinct protected guest run directories")
    for run in stage["runs"].values():
        require(type(run) is str and re.fullmatch(r"C:\\Program Files\\Backstage-E2-e3-pilot-[a-z0-9][a-z0-9-]{0,63}", run),
                "run path is outside the protected Windows Program Files root")
    require(all(type(stage[key]) is int and stage[key] > 0 for key in ("launcherPid", "socketInode"))
            and type(stage["socketDevice"]) is int and stage["socketDevice"] >= 0,
            "invalid pinned launcher or QMP inode")
    require(type(stage["guestUuid"]) is str, "invalid pinned guest UUID")
    uuid = UUID(stage["guestUuid"])
    require(str(uuid) == stage["guestUuid"], "guest UUID must be canonical")
    scope = SimpleNamespace(uuid=uuid, pid=stage["launcherPid"])
    for name in ("bundle", "disk", "socket"):
        path = Path(stage[name])
        require(path.is_absolute() and ".." not in path.parts, "scope path must be absolute and physical")
        setattr(scope, name, path)
    require(valid_hash(stage["rawMouseDeviceSha256"]) and stage["rawMouseDeviceSha256"] != "0" * 64,
            "expected the independently pinned baseline RawInput device")
    scope.peer = (stage["socketDevice"], stage["socketInode"])
    return scope


def prove_stage(stage, *, live=False):
    scope = structure(stage)
    for role, cap in ARTIFACTS.items():
        pin = stage["artifacts"][role]
        require(type(pin) is dict and set(pin) == {"path", "sha256"} and valid_hash(pin["sha256"]),
                "invalid protected artifact pin")
        current_file(pin["path"], cap, pin["sha256"], private=False, contents=False)
    route_pin = stage["operatorRoute"]
    require(type(route_pin) is dict and set(route_pin) == {"path", "sha256"}
            and valid_hash(route_pin["sha256"]), "invalid independent E3 operator route pin")
    route_bytes = current_file(route_pin["path"], 16_384, route_pin["sha256"])
    route = parse_route(object_json(route_bytes), live=False)
    require(all(getattr(scope, name) == getattr(route, name)
                for name in ("uuid", "pid", "bundle", "disk", "socket")),
            "the stage and independently pinned operator route identify different clones")
    scope.route = route
    if live:
        require(qmp.prove_local(scope) == (route.name, *scope.peer),
                "live protected QMP socket differs from the operator stage pin")
    return scope


def prepare(state, stage_path, pin):
    require(valid_hash(pin), "stage requires an independently recorded SHA-256")
    raw = current_file(stage_path, MAX_STAGE, pin)
    stage = object_json(raw)
    prove_stage(stage)
    qmp.private_path(state.parent, True)
    state.mkdir(mode=0o700)
    commit_file(state / "stage.json", raw)
    for profile, (_phase, _trials, _local, guest, mode) in PROFILES.items():
        phase = state / profile
        phase.mkdir(mode=0o700)
        shared = secrets.token_hex(32)
        host = secrets.token_hex(32)
        operator_nonce = secrets.token_hex(16)
        commit_file(phase / "transport.key", (shared + "\n").encode("ascii"))
        commit_file(phase / "host-journal.key", (host + "\n").encode("ascii"))
        secret = canonical({"operatorNonce": operator_nonce, "loopbackKey": shared,
                            "rawMouseDeviceSha256": stage["rawMouseDeviceSha256"]})
        commit_file(phase / "guest-grant.json", secret)
        stage_body = {"stageSha256": pin, "RunDirectory": stage["runs"][profile],
                      "E3PilotMode": mode, "guestPort": guest, "grantSha256": sha(secret)}
        seal_host(SimpleNamespace(directory=phase, host=bytes.fromhex(host)),
                  "guest-stage.json", b"host-operator-stage", stage_body)
    return {"stageSha256": pin, "phaseProfiles": list(PROFILES)}


def staged_phase(state, pin, profile, *, live=False):
    require(valid_hash(pin), "stage requires an independently recorded SHA-256")
    qmp.private_path(state, True)
    stage = object_json(current_file(state / "stage.json", MAX_STAGE, pin))
    scope = prove_stage(stage, live=live)
    phase = state / profile
    qmp.private_path(phase, True)
    shared = broker.read_key(phase / "transport.key")
    host = broker.read_key(phase / "host-journal.key")
    other = next(name for name in PROFILES if name != profile)
    all_keys = {shared, host, broker.read_key(state / other / "transport.key"),
                broker.read_key(state / other / "host-journal.key")}
    require(len(all_keys) == 4, "transport and host-only keys must differ across the two phases")
    staging = SimpleNamespace(directory=phase, host=host, stage_pin=pin)
    guest_stage = read_host_seal(staging, "guest-stage.json", b"host-operator-stage")
    grant = object_json(current_file(phase / "guest-grant.json", MAX_STAGE, guest_stage["grantSha256"]))
    phase_name, trials, local, guest, mode = PROFILES[profile]
    require(set(guest_stage) == {"stageSha256", "RunDirectory", "E3PilotMode", "guestPort", "grantSha256"}
            and set(grant) == {"operatorNonce", "loopbackKey", "rawMouseDeviceSha256"}
            and grant["rawMouseDeviceSha256"] == stage["rawMouseDeviceSha256"]
            and guest_stage["RunDirectory"] == stage["runs"][profile] and guest_stage["E3PilotMode"] == mode
            and grant["loopbackKey"] == shared.hex() and type(guest_stage["guestPort"]) is int
            and guest_stage["guestPort"] == guest and broker.nonce(grant["operatorNonce"]),
            "protected guest phase staging differs from the host profile")
    return SimpleNamespace(scope=scope, directory=phase, stage=stage, stage_pin=pin, profile=profile,
                           phase=phase_name, count=trials, local_port=local, guest_port=guest,
                           operator_nonce=grant["operatorNonce"], shared=shared, host=host)


def authenticate_ready(context, path, pin):
    require(valid_hash(pin), "ready receipt requires an independent SHA-256")
    receipt = object_json(current_file(path, MAX_RECORD, pin))
    require(set(receipt) == {"identity", "port", "operatorNonce", "windowsBuild", "signature"}
            and type(receipt["port"]) is int and receipt["port"] == context.guest_port
            and receipt["operatorNonce"] == context.operator_nonce
            and receipt["windowsBuild"] == context.stage["windowsBuild"] and valid_hash(receipt["signature"]),
            "ready receipt differs from the protected phase staging")
    body = {key: value for key, value in receipt.items() if key != "signature"}
    require(hmac.compare_digest(receipt["signature"], broker.tag(context.shared, b"ready", body)),
            "live guest readiness signature did not verify")
    identity = receipt["identity"]
    broker.check_identity(identity, context.scope)
    require(identity["phase"] == context.phase and identity["trials"] == context.count,
            "live guest requested a phase/count outside the two approved pilot profiles")
    return identity


def accept_host(context):
    claim = read_host_seal(context, "claim.json", b"host-operator-claim")
    receipt = read_host_seal(context, "host-result.json", b"host-operator-result")
    require(receipt["claim"] == claim, "host result is for a different readiness claim")
    identity = claim["identity"]
    result = receipt["result"]
    require(result["phase"] == context.phase and result["runNonce"] == identity["runNonce"]
            and type(result["trials"]) is int and result["trials"] == context.count and result["closed"] is True
            and result["fullE3Qualified"] is False, "broker result differs from the fixed protected pilot")
    journal = context.directory / "broker" / "host-journal.jsonl"
    require(broker.verify_journal(journal, context.shared, context.host, identity) == result["journalSignature"],
            "host-only journal differs from the protected broker result")
    return claim, result


def seal_host(context, name, domain, body):
    commit_file(context.directory / name, canonical({
        "body": body, "signature": broker.tag(context.host, domain, body),
    }))


def read_host_seal(context, name, domain):
    record = object_json(current_file(context.directory / name, MAX_RECORD))
    require(set(record) == {"body", "signature"} and type(record["body"]) is dict
            and valid_hash(record["signature"])
            and hmac.compare_digest(record["signature"], broker.tag(context.host, domain, record["body"])),
            "host-only operator receipt failed authentication")
    require(record["body"]["stageSha256"] == context.stage_pin, "host-only receipt changed stage")
    return record["body"]


def recover_scope(context, path, pin, *, live):
    replacement = object_json(current_file(path, MAX_STAGE, pin))
    scope = prove_stage(replacement, live=False)
    original = context.stage
    fixed_fields = ("guestUuid", "bundle", "disk", "rawMouseDeviceSha256", "runs", "windowsBuild")
    require(all(replacement[field] == original[field] for field in fixed_fields)
            and all(replacement["artifacts"][role]["sha256"] == original["artifacts"][role]["sha256"]
                    for role in ARTIFACTS),
            "recovery stage changed the baseline clone, Windows build, RawInput pin, protected runs, or artifact bytes")
    if live:
        require(qmp.prove_local(scope) == (scope.route.name, *scope.peer),
                "live recovery QMP socket differs from the operator stage pin")
    return scope


def dispatch(state, pin, profile, ready, ready_sha, *, dry_run=False, execute=None,
             recovery_stage=None, recovery_sha=None):
    recovering = recovery_stage is not None or recovery_sha is not None
    require(not recovering or (profile == "guarded-smoke-2" and recovery_stage is not None
                               and valid_hash(recovery_sha)),
            "recovery requires guarded smoke and an independently pinned replacement stage")
    context = staged_phase(state, pin, profile, live=not dry_run and not recovering)
    identity = authenticate_ready(context, ready, ready_sha)
    if profile == "guarded-smoke-2":
        baseline = staged_phase(state, pin, "baseline-1")
        prior = read_host_seal(baseline, "verified.json", b"host-operator-verified")
        require(prior["profile"] == "baseline-1" and prior["windowsBuild"] == context.stage["windowsBuild"]
                and identity["runNonce"] != prior["runNonce"]
                and identity["leaseNonce"] != prior["leaseNonce"], "guarded pilot lacks a distinct verified baseline")
    claim = {"stageSha256": pin, "profile": profile, "readySha256": ready_sha, "identity": identity}
    require(not (context.directory / "claim.json").exists(), "pilot phase already claimed; do not retry")
    if recovering:
        context.scope = recover_scope(context, recovery_stage, recovery_sha, live=not dry_run)
        claim["recoveryStageSha256"] = recovery_sha
    if dry_run:
        return {"profile": profile, "localPort": context.local_port, "guestPort": context.guest_port,
                "trials": context.count, "wouldDispatch": False, "runNonce": identity["runNonce"]}
    seal_host(context, "claim.json", b"host-operator-claim", claim)
    runner = broker.run_phase if execute is None else execute
    result = runner(context.scope, identity, context.directory / "broker",
                    context.directory / "transport.key", context.directory / "host-journal.key",
                    context.local_port, context.guest_port,
                    first_motion_delay_ns=broker.BASELINE_RAW_DELAY_NS if profile == "baseline-1" else 0)
    seal_host(context, "host-result.json", b"host-operator-result",
              {"stageSha256": pin, "claim": claim, "result": result})
    accept_host(context)
    return {"profile": profile, "hostJournalVerified": True, "guestJoinVerified": False}


def signed_body(context, frame, kind):
    require(type(frame) is dict and frame.get("version") == broker.VERSION and frame.get("kind") == kind
            and valid_hash(frame.get("signature")), "unexpected authenticated transcript frame")
    body = {key: value for key, value in frame.items() if key not in {"kind", "version", "signature"}}
    require(hmac.compare_digest(broker.signed(context.shared, kind, body)["signature"], frame["signature"]),
            "guest transcript contains an invalid frame signature")
    return body


def validate_wire(context, identity, raw):
    require(raw.endswith(b"\n"), "guest transcript did not close on a record boundary")
    lines = raw.splitlines()
    order = [("host", "begin"), ("guest", "hello")] + [
        ("host", "offer"), ("guest", "armed"), ("host", "receipt"), ("guest", "sample")
    ] * context.count + [("host", "finish"), ("guest", "closed")]
    require(len(lines) == len(order), "guest transcript differs from the exact pilot frame count")
    journal = current_file(context.directory / "broker" / "host-journal.jsonl", MAX_TRANSCRIPT)
    journal_rows = [object_json(line) for line in journal.splitlines()]
    journal_frames = iter(row["payload"] for row in journal_rows)
    common = None
    for index, (line, (direction, kind)) in enumerate(zip(lines, order)):
        require(0 < len(line) <= MAX_RECORD, "oversized guest transcript frame")
        event = object_json(line)
        require(set(event) == {"direction", "frame"} and event["direction"] == direction,
                "guest transcript direction or envelope differs")
        frame = event["frame"]
        signed_body(context, frame, kind)
        if kind == "begin":
            common = {"identity": identity, "sessionNonce": journal_rows[0]["payload"]["sessionNonce"]}
            require(broker.nonce(common["sessionNonce"]), "invalid exact broker session")
        if kind in {"begin", "finish"}:
            broker.exact_fields(frame, common)
        if kind in {"hello", "armed", "receipt", "sample", "closed"}:
            match = next(journal_frames, None)
            require(match is not None and canonical(frame) == canonical(match),
                    "independent guest frame differs from the durable host journal")
        if kind == "offer":
            trial = (index - 2) // 4
            armed = journal_rows[1 + trial * 3]["payload"]
            broker.exact_fields(frame, {key: armed[key] for key in TRIAL_FIELDS})
    require(next(journal_frames, None) is None, "guest transcript omitted a durable host record")
    return journal_rows


def check_raw_input(context, identity, raw, journal_rows):
    require(set(raw) == {"identity", "scope", "grant", "receipt", "window", "packet", "nativeQpc", "signature"}
            and valid_hash(raw["signature"]), "unexpected baseline RawInput witness shape")
    body = {key: value for key, value in raw.items() if key != "signature"}
    require(hmac.compare_digest(raw["signature"], broker.tag(context.shared, b"baseline-raw", body))
            and canonical(raw["identity"]) == canonical(identity), "baseline RawInput identity or signature differs")
    armed, receipt = (journal_rows[index]["payload"] for index in (1, 2))
    require(canonical(raw["scope"]) == canonical({key: armed[key] for key in TRIAL_FIELDS})
            and canonical(raw["grant"]) == canonical({key: armed[key] for key in ("signature", "guestIssuedNs", "guestExpiresNs")})
            and canonical(raw["receipt"]) == canonical({key: receipt[key] for key in ("signature", "hostSignature", "hostMotionNs")}),
            "baseline RawInput witness does not bind the exact arm and hardware receipt")
    window = raw["window"]
    names = ("beforeGrant", "grantPublished", "receiptObserved", "captureEnded")
    require(type(window) is dict and set(window) == set(names), "unexpected RawInput clock window")
    clocks = [window[name] for name in names]
    for clock in clocks:
        require(type(clock) is dict and set(clock) == {"tick64Ms", "qpc", "monotonicNs"}
                and all(type(value) is int and 0 < value < 2**64 for value in clock.values()),
                "invalid native RawInput clock")
    before, published, seen, ended = clocks
    require(all(a[key] < b[key] for a, b in zip(clocks, clocks[1:]) for key in ("qpc", "monotonicNs"))
            and all(a["tick64Ms"] <= b["tick64Ms"] for a, b in zip(clocks, clocks[1:]))
            and before["monotonicNs"] <= armed["guestIssuedNs"] <= published["monotonicNs"] <= seen["monotonicNs"]
            and ended["monotonicNs"] < armed["guestExpiresNs"],
            "RawInput capture window does not fit the signed grant")
    packet = raw["packet"]
    numeric = {"flags", "buttonFlags", "observedUnixNs", "messageTick32Ms", "messageTick64Ms",
               "tick64Ms", "qpc", "monotonicNs"}
    require(type(packet) is dict and set(packet) == numeric | {"device", "delta"}
            and all(type(packet[key]) is int and 0 <= packet[key] < 2**64 for key in numeric)
            and packet["observedUnixNs"] > 0 and packet["messageTick32Ms"] < 2**32
            and packet["device"] == context.stage["rawMouseDeviceSha256"]
            and canonical(packet["delta"]) == canonical(broker.DELTA)
            and packet["flags"] == packet["buttonFlags"] == 0,
            "expected exactly one relative RawInput packet from the approved physical route")
    observed = packet["tick64Ms"]
    arrived = observed - ((observed - packet["messageTick32Ms"]) & 0xffff_ffff)
    require(arrived == packet["messageTick64Ms"]
            and published["tick64Ms"] < arrived <= observed <= ended["tick64Ms"]
            and published["qpc"] < packet["qpc"] <= ended["qpc"]
            and published["monotonicNs"] < packet["monotonicNs"] <= ended["monotonicNs"],
            "baseline RawInput packet does not independently follow the published grant")
    samples = raw["nativeQpc"]
    fields = ("controlArmed", "observerArmed", "controlCrossed", "observerCrossed",
              "resetAuthorized", "controlReturned", "observerReturned")
    require(type(samples) is dict and set(samples) == set(fields)
            and all(type(value) is int and 0 < value < 2**64 for value in samples.values()),
            "missing native arm, crossing or reset witnesses")
    sequence = [samples[key] for key in fields[:2]] + [before["qpc"], ended["qpc"]] + [samples[key] for key in fields[2:]]
    require(all(a < b for a, b in zip(sequence, sequence[1:])),
            "native RawInput crossing and reset witness ordering changed")


def check_installer(context, report, result):
    require(report["exercise"] == "E3Cursor" and report["platform"] == "ARM64"
            and report["phase"] == "complete" and report["ok"] is True
            and report["error"] is None and report["cleanupErrors"] == []
            and report["exerciseProcessExit"] == report["nativeProcessExit"] == "verified"
            and broker.nonce(report["runId"]),
            "protected installer did not confirm native completion and teardown")
    for archive, field in (("archive", "archiveSha256"), ("e3Archive", "e3ArchiveSha256")):
        require(report[field].lower() == context.stage["artifacts"][archive]["sha256"],
                "installer record differs from the staged protected archive")
    require(report["baselinePnp"] == report["restoredPnp"]
            and type(report["baselinePnp"]) is list and report["baselinePnp"],
            "protected installer did not restore its PnP inventory")
    console = report["console"]
    exits = report["consoleTaskExit"]
    require(set(console) == set(exits) == {"Baseline", "Exercise", "Restored"}
            and all(type(value) is int and value == 0x2E21 for value in exits.values())
            and all(row["ok"] is True and row["childrenJoined"] is True and row["phase"] == phase
                    for phase, row in console.items())
            and console["Baseline"]["topology"] == console["Restored"]["topology"],
            "installer report did not verify scheduled joins and topology restoration")
    require(report["windowsBuild"] == context.stage["windowsBuild"]
            and all(row["windowsBuild"] == report["windowsBuild"] for row in console.values()),
            "installer and all three limited console reports must match the pinned Windows servicing build")
    captured = console["Exercise"]["e3Cursor"]
    require(captured["archiveSha256"].lower() == context.stage["artifacts"]["e3Archive"]["sha256"]
            and canonical(captured["measurement"]) == canonical(result),
            "protected installer archived a different independent guest result")


def verify(state, pin, profile, result_path, result_sha, wire_path, wire_sha, installer_path, installer_sha,
           baseline_raw_path=None, baseline_raw_sha=None):
    context = staged_phase(state, pin, profile)
    claim, host = accept_host(context)
    require(all(valid_hash(item) for item in (result_sha, wire_sha, installer_sha)),
            "guest evidence requires independent SHA-256 pins")
    result = object_json(current_file(result_path, MAX_RECORD, result_sha))
    baseline = profile == "baseline-1"
    required = {"cursorRepeatComplete", "processes", "leaseRestored", "allChildrenJoined",
                "identity", "transcriptSha256", "guestRawInputWitness", "windowsBuild", "signature"}
    if baseline:
        required.add("baselineRawInputSha256")
    require(required <= set(result) <= required | {"error"}
            and result.get("error") is None and valid_hash(result["signature"]),
            "unexpected completed native guest evidence shape")
    body = {key: value for key, value in result.items() if key != "signature"}
    require(hmac.compare_digest(result["signature"], broker.tag(context.shared, b"result", body))
            and all(result[key] is True for key in ("cursorRepeatComplete", "leaseRestored", "allChildrenJoined"))
            and result["guestRawInputWitness"] is baseline
            and result["windowsBuild"] == context.stage["windowsBuild"]
            and canonical(result["identity"]) == canonical(claim["identity"])
            and result["transcriptSha256"] == wire_sha,
            "signed native guest completion differs from the protected pilot")
    processes = result["processes"]
    require(type(processes) is list and len(processes) == len(CHILDREN), "invalid joined native child inventory")
    names = []
    for process in processes:
        require(type(process) is dict and set(process) == {"name", "exit", "errors", "joined", "forced"}
                and type(process["name"]) is str and re.fullmatch(r"[a-z][a-z0-9-]{1,31}", process["name"])
                and type(process["exit"]) is int and process["exit"] == 0 and process["errors"] == []
                and process["joined"] is True and process["forced"] is False,
                "native pilot recorded an unjoined, forced or failed process")
        names.append(process["name"])
    require(names == CHILDREN, "native pilot child roles did not match the pinned fixture")
    raw = current_file(wire_path, MAX_TRANSCRIPT, wire_sha)
    identity = claim["identity"]
    journal_rows = validate_wire(context, identity, raw)
    if baseline:
        require(baseline_raw_path is not None and valid_hash(baseline_raw_sha)
                and result["baselineRawInputSha256"] == baseline_raw_sha,
                "baseline requires the independently pinned physical RawInput witness")
        witness = object_json(current_file(baseline_raw_path, MAX_RECORD, baseline_raw_sha))
        check_raw_input(context, identity, witness, journal_rows)
    else:
        require(baseline_raw_path is None and baseline_raw_sha is None,
                "guarded smoke must not attach a baseline RawInput witness")
    installer = object_json(current_file(installer_path, MAX_INSTALLER, installer_sha))
    check_installer(context, installer, result)
    if not baseline:
        previous = staged_phase(state, pin, "baseline-1")
        baseline_proof = read_host_seal(previous, "verified.json", b"host-operator-verified")
        require(installer["runId"] != baseline_proof["installerRunId"],
                "guarded smoke did not have an independent protected installer invocation")
    proof = {"stageSha256": pin, "profile": profile, "runNonce": identity["runNonce"],
             "leaseNonce": identity["leaseNonce"], "guestResultSha256": result_sha, "guestTranscriptSha256": wire_sha,
             "installerResultSha256": installer_sha, "installerRunId": installer["runId"],
             "hostJournalSignature": host["journalSignature"], "windowsBuild": context.stage["windowsBuild"],
             "fullE3Qualified": False}
    if baseline:
        proof["baselineRawInputSha256"] = baseline_raw_sha
    if "recoveryStageSha256" in claim:
        proof["recoveryStageSha256"] = claim["recoveryStageSha256"]
    seal_host(context, "verified.json", b"host-operator-verified", proof)
    return proof


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    init = commands.add_parser("prepare", help="check host pins and create two private phase grant files")
    init.add_argument("state", type=Path)
    init.add_argument("stage", type=Path)
    init.add_argument("stage_sha256")
    for name in ("dispatch", "verify"):
        command = commands.add_parser(name)
        command.add_argument("state", type=Path)
        command.add_argument("stage_sha256")
        command.add_argument("profile", choices=PROFILES)
    motion = commands.choices["dispatch"]
    motion.add_argument("--ready", required=True, type=Path)
    motion.add_argument("--ready-sha256", required=True)
    motion.add_argument("--dry-run", action="store_true")
    motion.add_argument("--recovery-stage", type=Path, help="replacement live stage for unclaimed guarded smoke")
    motion.add_argument("--recovery-stage-sha256", help="independent replacement stage pin")
    finish = commands.choices["verify"]
    finish.add_argument("--result", required=True, type=Path)
    finish.add_argument("--result-sha256", required=True)
    finish.add_argument("--wire", required=True, type=Path)
    finish.add_argument("--wire-sha256", required=True)
    finish.add_argument("--installer-result", required=True, type=Path)
    finish.add_argument("--installer-result-sha256", required=True)
    finish.add_argument("--baseline-raw-input", type=Path)
    finish.add_argument("--baseline-raw-input-sha256")
    options = parser.parse_args()
    try:
        if options.command == "prepare":
            output = prepare(options.state, options.stage, options.stage_sha256)
        elif options.command == "dispatch":
            output = dispatch(options.state, options.stage_sha256, options.profile, options.ready,
                              options.ready_sha256, dry_run=options.dry_run,
                              recovery_stage=options.recovery_stage, recovery_sha=options.recovery_stage_sha256)
        else:
            output = verify(options.state, options.stage_sha256, options.profile, options.result,
                            options.result_sha256, options.wire, options.wire_sha256,
                            options.installer_result, options.installer_result_sha256,
                            options.baseline_raw_input, options.baseline_raw_input_sha256)
    except (ValueError, OSError, TypeError, KeyError, IndexError, RecursionError) as error:
        print(f"E3 operator stopped: {error}", file=sys.stderr)
        return 1
    print(canonical(output).decode("ascii"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
