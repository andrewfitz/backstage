#!/usr/bin/env python3
"""Stage and verify only the independently gated ordinary guarded E3 10,000 run."""

import argparse
import hashlib
import hmac
from pathlib import Path
import re
import secrets
import sys
from types import SimpleNamespace
import zipfile

import e3_full_evidence as evidence
import e3_hardware_batch_host as broker
import e3_host_operator as pilot
import e3_qmp as qmp


PROFILE = "guarded-10000"
MODE = "cursor-repeat-guarded"
LOCAL_PORT, GUEST_PORT = 55233, 54233
PHASE = "guarded"
COUNT = evidence.COUNT
SCOPE_FIELDS = pilot.STAGE_FIELDS - {"version", "artifacts", "runs"}
FULL_FIELDS = SCOPE_FIELDS | {"version", "artifacts", "run", "pilotState", "pilotStageSha256", "pilotVerified"}
PROTECTED_MEMBERS = {"BackstageDisplay.dll", "BackstageDisplay.inf", "control-contract.exe"}
JOINED_SMALL = {"loopback-ready.json", "result.json", "protected-result.json"}
LINEAGE_CLAIM = "full-guarded-consumed.json"
require = pilot.require


def bytes_from_archive(path):
    with zipfile.ZipFile(path) as archive:
        entries = archive.infolist()
        require(len(entries) == 7 and len({row.filename for row in entries}) == 7
                and PROTECTED_MEMBERS <= {row.filename for row in entries}, "unexpected protected driver assembly")
        return {
            role: hashlib.sha256(archive.read(role)).hexdigest()
            for role in PROTECTED_MEMBERS
            if 0 < archive.getinfo(role).file_size <= 16 * 1024**2
        }


def pilot_lineage(stage):
    require(set(stage) == FULL_FIELDS and type(stage["version"]) is int and stage["version"] == pilot.STAGE_VERSION,
            "invalid ordinary guarded full stage")
    prior = Path(stage["pilotState"])
    qmp.private_path(prior, True)
    pin = stage["pilotStageSha256"]
    require(pilot.valid_hash(pin), "missing independent pilot stage SHA-256")
    old = pilot.object_json(pilot.current_file(prior / "stage.json", pilot.MAX_STAGE, pin))
    require(all(stage[field] == old[field] for field in SCOPE_FIELDS),
            "full run differs from the pilot clone, live QMP socket, launcher or SSH route")
    require(type(stage["run"]) is str and
            re.fullmatch(r"C:\\Program Files\\Backstage-E2-e3-pilot-[a-z0-9][a-z0-9-]{0,63}", stage["run"])
            and stage["run"] not in old["runs"].values(), "expected a fresh protected full guest run directory")
    pins = stage["pilotVerified"]
    require(type(pins) is dict and set(pins) == set(pilot.PROFILES)
            and all(pilot.valid_hash(item) for item in pins.values()), "both authenticated pilot receipts must be independently pinned")
    return prior, old


def prove_full(stage, *, live=False):
    prior, old = pilot_lineage(stage)
    compatible = {key: value for key, value in stage.items() if key in pilot.STAGE_FIELDS}
    compatible["runs"] = old["runs"]
    scope = pilot.prove_stage(compatible, live=live)
    previous = bytes_from_archive(old["artifacts"]["archive"]["path"])
    current = bytes_from_archive(stage["artifacts"]["archive"]["path"])
    require(previous == current and set(current) == PROTECTED_MEMBERS,
            "full protected driver or control-contract differs from verified pilot staging")
    verified = []
    keys = set()
    for profile, (_phase, count, *_rest) in pilot.PROFILES.items():
        context = pilot.staged_phase(prior, stage["pilotStageSha256"], profile)
        path = context.directory / "verified.json"
        pilot.current_file(path, pilot.MAX_RECORD, stage["pilotVerified"][profile])
        proof = pilot.read_host_seal(context, "verified.json", b"host-operator-verified")
        claim, host = pilot.accept_host(context)
        require("recoveryStageSha256" not in claim and "recoveryStageSha256" not in proof,
                "full guarded admission requires both pilots on the same launcher and route")
        identity = claim["identity"]
        broker.check_identity(identity, scope)
        require(claim["profile"] == proof["profile"] == profile
                and identity["phase"] == context.phase and identity["trials"] == count
                and proof["runNonce"] == identity["runNonce"] and proof["leaseNonce"] == identity["leaseNonce"]
                and proof["hostJournalSignature"] == host["journalSignature"]
                and proof["fullE3Qualified"] is False and broker.nonce(proof["installerRunId"])
                and proof["windowsBuild"] == stage["windowsBuild"]
                and all(pilot.valid_hash(proof[name]) for name in (
                    "guestResultSha256", "guestTranscriptSha256", "installerResultSha256")),
                "pilot did not independently verify protected cursor, host journal and installer teardown")
        if profile == "baseline-1":
            require(pilot.valid_hash(proof.get("baselineRawInputSha256")), "baseline RawInput witness is unverified")
        else:
            require("baselineRawInputSha256" not in proof and type(host["callbackP99Ns"]) is int
                    and host["callbackP99Ns"] > 0, "guarded smoke did not prove both scoped native callbacks")
        verified.append(proof)
        keys.update((context.shared, context.host))
    require(len(keys) == 4 and all(verified[0][name] != verified[1][name]
            for name in ("runNonce", "leaseNonce", "installerRunId")), "pilot phases reused evidence or credentials")
    return scope, prior, verified, keys


def prepare(state, path, pin):
    require(pilot.valid_hash(pin), "full stage requires an independent SHA-256 pin")
    raw = pilot.current_file(path, pilot.MAX_STAGE, pin)
    stage = pilot.object_json(raw)
    _, prior, _, keys = prove_full(stage)
    require(not (prior / LINEAGE_CLAIM).exists(), "this pilot lineage already attempted an ordinary full run")
    qmp.private_path(state.parent, True)
    state.mkdir(mode=0o700)
    shared, host = secrets.token_bytes(32), secrets.token_bytes(32)
    require(len(keys | {shared, host}) == 6, "full transport and host-only credentials must be fresh")
    pilot.commit_file(state / "stage.json", raw)
    pilot.commit_file(state / "transport.key", (shared.hex() + "\n").encode("ascii"))
    pilot.commit_file(state / "host-journal.key", (host.hex() + "\n").encode("ascii"))
    grant = pilot.canonical({"operatorNonce": secrets.token_hex(16), "loopbackKey": shared.hex(),
                             "rawMouseDeviceSha256": stage["rawMouseDeviceSha256"]})
    pilot.commit_file(state / "guest-grant.json", grant)
    context = SimpleNamespace(directory=state, host=host)
    pilot.seal_host(context, "guest-stage.json", b"host-operator-stage",
                    {"stageSha256": pin, "RunDirectory": stage["run"],
                     "E3PilotMode": MODE, "guestPort": GUEST_PORT, "grantSha256": pilot.sha(grant)})
    return {"stageSha256": pin, "profile": PROFILE}


def context_for(state, pin, *, live=False):
    require(pilot.valid_hash(pin), "full stage requires an independent SHA-256 pin")
    qmp.private_path(state, True)
    stage = pilot.object_json(pilot.current_file(state / "stage.json", pilot.MAX_STAGE, pin))
    scope, prior, previous, keys = prove_full(stage, live=live)
    shared, host = (broker.read_key(state / name) for name in ("transport.key", "host-journal.key"))
    require(len(keys | {shared, host}) == 6, "full credentials differ from all pilot keys")
    context = SimpleNamespace(scope=scope, directory=state, stage=stage, stage_pin=pin,
                              profile=PROFILE, phase=PHASE, count=COUNT, guest_port=GUEST_PORT,
                              shared=shared, host=host, prior=prior, previous=previous)
    provision = pilot.read_host_seal(context, "guest-stage.json", b"host-operator-stage")
    grant = pilot.object_json(pilot.current_file(state / "guest-grant.json", pilot.MAX_STAGE, provision["grantSha256"]))
    require(provision["RunDirectory"] == stage["run"] and provision["E3PilotMode"] == MODE
            and provision["guestPort"] == GUEST_PORT
            and set(grant) == {"operatorNonce", "loopbackKey", "rawMouseDeviceSha256"}
            and grant["rawMouseDeviceSha256"] == stage["rawMouseDeviceSha256"]
            and grant["loopbackKey"] == shared.hex() and broker.nonce(grant["operatorNonce"]),
            "full guest staging differs from the authorized lineage")
    context.operator_nonce = grant["operatorNonce"]
    return context


def dispatch(state, pin, ready, ready_sha, *, dry_run=False, execute=None):
    context = context_for(state, pin, live=not dry_run)
    identity = pilot.authenticate_ready(context, ready, ready_sha)
    require(all(identity[name] != previous[name] for previous in context.previous
                for name in ("runNonce", "leaseNonce")), "full phase reused a verified pilot nonce")
    claim = {"stageSha256": pin, "profile": PROFILE, "identity": identity, "readySha256": ready_sha,
             "pilotStageSha256": context.stage["pilotStageSha256"], "pilotVerified": context.stage["pilotVerified"]}
    require(not (state / "claim.json").exists() and not (context.prior / LINEAGE_CLAIM).exists(),
            "this guarded full phase or pilot lineage already attempted dispatch")
    if dry_run:
        return {"profile": PROFILE, "trials": COUNT, "guestPort": GUEST_PORT, "localPort": LOCAL_PORT,
                "wouldDispatch": False}
    ledger = SimpleNamespace(directory=context.prior, host=context.host)
    pilot.seal_host(ledger, LINEAGE_CLAIM, b"full-guarded-lineage", claim)
    pilot.seal_host(context, "claim.json", b"host-operator-claim", claim)
    runner = broker.run_phase if execute is None else execute
    result = runner(context.scope, identity, state / "broker", state / "transport.key", state / "host-journal.key",
                    LOCAL_PORT, GUEST_PORT)
    pilot.seal_host(context, "host-result.json", b"host-operator-result",
                    {"stageSha256": pin, "claim": claim, "result": result})
    pilot.accept_host(context)
    return {"profile": PROFILE, "hostJournalVerified": True, "guestJoinVerified": False}


def manifest_for(context, path, pin, claim):
    require(pilot.valid_hash(pin), "full copyout manifest SHA-256 requires an independent pin")
    raw = pilot.current_file(path, pilot.MAX_RECORD, pin)
    report = pilot.object_json(raw)
    require(set(report) == {"version", "phase", "operatorNonce", "runId", "runNonce", "files"}
            and type(report["version"]) is int and report["version"] == 1
            and report["phase"] == PHASE and report["operatorNonce"] == context.operator_nonce
            and report["runNonce"] == claim["identity"]["runNonce"] and broker.nonce(report["runId"]),
            "full protected evidence manifest changed phase or nonce")
    rows = {}
    for row in report["files"]:
        require(set(row) == {"role", "size", "records", "sha256"} and row["role"] not in rows
                and type(row["size"]) is int and 0 <= row["size"] <= evidence.MAX_STREAM
                and pilot.valid_hash(row["sha256"]), "invalid or duplicate protected full evidence row")
        rows[row["role"]] = row
    require(set(rows) == evidence.STREAMS | JOINED_SMALL, "protected manifest omitted independent full evidence")
    require(rows["loopback-ready.json"]["sha256"] == claim["readySha256"], "protected readiness differs from dispatched receipt")
    return report["runId"], rows


def verify(state, pin, joined, manifest, manifest_sha):
    context = context_for(state, pin)
    claim, host = pilot.accept_host(context)
    require(type(host["phaseDurationNs"]) is int and 0 < host["phaseDurationNs"] < broker.FULL_PHASE_LIMIT_NS
            and pilot.canonical(host["qmpMouseDevices"]) == pilot.canonical(broker.FULL_HID_ROUTE),
            "full host clock budget or exact positive-control HID route did not verify")
    ledger = SimpleNamespace(directory=context.prior, host=context.host, stage_pin=pin)
    require(pilot.read_host_seal(ledger, LINEAGE_CLAIM, b"full-guarded-lineage") == claim,
            "full phase lacks its exact durable pilot lineage claim")
    identity = claim["identity"]
    run_id, rows = manifest_for(context, manifest, manifest_sha, claim)
    qmp.private_path(joined, True)
    joined_names = {path.name for path in joined.iterdir()}
    require(joined_names in (set(rows), set(rows) | {"manifest.json"}), "unexpected aggregated full evidence files")
    if "manifest.json" in joined_names:
        pilot.current_file(joined / "manifest.json", pilot.MAX_RECORD, manifest_sha)

    def small(name, bound):
        raw = pilot.current_file(joined / name, bound, rows[name]["sha256"])
        require(len(raw) == rows[name]["size"], "full small evidence length changed")
        return pilot.object_json(raw)

    small("loopback-ready.json", pilot.MAX_RECORD)
    guest = small("result.json", pilot.MAX_RECORD)
    install = small("protected-result.json", pilot.MAX_INSTALLER)
    body = {k: v for k, v in guest.items() if k != "signature"}
    expected = {"cursorRepeatComplete", "processes", "guestRawInputWitness", "identity",
                "transcriptSha256", "streams", "leaseRestored", "allChildrenJoined", "windowsBuild", "signature"}
    require(expected <= set(guest) <= expected | {"error"} and guest.get("error") is None
            and all(guest[k] is True for k in ("cursorRepeatComplete", "leaseRestored", "allChildrenJoined"))
            and guest["windowsBuild"] == context.stage["windowsBuild"]
            and guest["guestRawInputWitness"] is False and pilot.canonical(guest["identity"]) == pilot.canonical(identity)
            and pilot.valid_hash(guest["signature"])
            and hmac.compare_digest(guest["signature"], broker.tag(context.shared, b"result", body)),
            "full guarded native result signature or identity changed")
    require(guest["processes"] == [{"name": name, "exit": 0, "errors": [], "joined": True, "forced": False}
                                   for name in pilot.CHILDREN]
            and all(type(row["exit"]) is int and row["joined"] is True and row["forced"] is False
                    for row in guest["processes"]), "full native guest join failed")
    require(set(guest["streams"]) == evidence.STREAMS and
            all(info == {"bytes": rows[role]["size"], "records": rows[role]["records"], "sha256": rows[role]["sha256"]}
                for role, info in guest["streams"].items())
            and guest["transcriptSha256"] == rows["loopback-wire.jsonl"]["sha256"],
            "full protected copyout and signed independent stream pins disagree")
    pilot.check_installer(context, install, guest)
    require(install["runId"] == run_id and all(run_id != proof["installerRunId"] for proof in context.previous),
            "full protected installer invocation was reused or changed")
    p99 = evidence.verify(joined, state / "broker" / "host-journal.jsonl", context, identity, guest["streams"], host)
    proof = {"stageSha256": pin, "profile": PROFILE, "runNonce": identity["runNonce"],
             "leaseNonce": identity["leaseNonce"], "installerRunId": run_id,
             "manifestSha256": manifest_sha, "hostJournalSignature": host["journalSignature"],
             "trials": COUNT, "callbackP99Ns": p99, "ordinaryGuarded10000Verified": True,
             "windowsBuild": context.stage["windowsBuild"], "fullE3Qualified": False}
    pilot.seal_host(context, "verified.json", b"host-operator-verified", proof)
    return proof


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    build = actions.add_parser("prepare")
    run = actions.add_parser("dispatch")
    check = actions.add_parser("verify")
    for action in (build, run, check):
        action.add_argument("state", type=Path)
        action.add_argument("stage_sha256")
    build.add_argument("stage", type=Path)
    run.add_argument("--ready", required=True, type=Path)
    run.add_argument("--ready-sha256", required=True)
    run.add_argument("--dry-run", action="store_true")
    check.add_argument("--joined", required=True, type=Path)
    check.add_argument("--manifest", required=True, type=Path)
    check.add_argument("--manifest-sha256", required=True)
    options = parser.parse_args()
    try:
        common = options.state, options.stage_sha256
        if options.action == "prepare":
            result = prepare(common[0], options.stage, common[1])
        elif options.action == "dispatch":
            result = dispatch(*common, options.ready, options.ready_sha256, dry_run=options.dry_run)
        else:
            result = verify(*common, options.joined, options.manifest, options.manifest_sha256)
    except (ValueError, OSError, KeyError, TypeError, IndexError, RecursionError, zipfile.BadZipFile) as error:
        print(f"Ordinary full E3 operator stopped: {error}", file=sys.stderr)
        return 1
    print(pilot.canonical(result).decode("ascii"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
