"""Phase 6 checks against the Win32 fixture and independent guest observations."""

import json
import math
from pathlib import Path
import struct
import zlib

from support import Suite, SuiteSkip, require


PINK = bytes.fromhex("EA34B9")
GREEN = bytes.fromhex("24C78F")
TITLE = "Backstage Win32 Fixture"


def png_markers(path: Path) -> tuple[int, int, dict[bytes, int]]:
    """Validate the PNG stream and count opaque, exact fixture marker pixels."""
    with path.open("rb") as image:
        require(image.read(8) == b"\x89PNG\r\n\x1a\n", f"{path}: invalid PNG signature")
        compressed = bytearray()
        dimensions = None
        ended = False
        while not ended:
            header = image.read(8)
            require(len(header) == 8, f"{path}: missing PNG chunk or IEND")
            length, kind = struct.unpack(">I4s", header)
            require(length <= 128_000_000, f"{path}: PNG chunk is too large")
            data = image.read(length)
            crc = image.read(4)
            require(len(data) == length and len(crc) == 4
                    and zlib.crc32(data, zlib.crc32(kind)) == int.from_bytes(crc, "big"),
                    f"{path}: invalid {kind!r} chunk")
            if dimensions is None:
                require(kind == b"IHDR" and length == 13, f"{path}: invalid PNG header")
                width, height, depth, color, compression, filtering, interlace = struct.unpack(
                    ">IIBBBBB", data
                )
                require(0 < width and 0 < height and width * height <= 40_000_000,
                        f"{path}: unreasonable PNG dimensions {width}x{height}")
                require(depth == 8 and color in (2, 6) and compression == filtering == interlace == 0,
                        f"{path}: expected noninterlaced 8-bit RGB or RGBA capture")
                dimensions = (width, height)
                channels = 3 if color == 2 else 4
            elif kind == b"IDAT":
                compressed.extend(data)
                require(len(compressed) <= 200_000_000, f"{path}: too much PNG data")
            elif kind == b"IEND":
                require(length == 0 and not image.read(1), f"{path}: invalid PNG end")
                ended = True

    stride = width * channels
    size = height * (stride + 1)
    decoder = zlib.decompressobj()
    pixels = decoder.decompress(compressed, size + 1)
    require(len(pixels) == size and decoder.eof and not decoder.unused_data,
            f"{path}: invalid PNG scanline data")
    counts = {PINK: 0, GREEN: 0}
    previous = bytearray(stride)
    for offset in range(0, size, stride + 1):
        filter_type = pixels[offset]
        require(filter_type <= 4, f"{path}: invalid PNG row filter")
        row = bytearray(pixels[offset + 1:offset + stride + 1])
        if filter_type:
            for index in range(stride):
                left = row[index - channels] if index >= channels else 0
                above = previous[index]
                if filter_type == 1:
                    prediction = left
                elif filter_type == 2:
                    prediction = above
                elif filter_type == 3:
                    prediction = (left + above) // 2
                else:
                    upper_left = previous[index - channels] if index >= channels else 0
                    base = left + above - upper_left
                    left_distance = abs(base - left)
                    above_distance = abs(base - above)
                    corner_distance = abs(base - upper_left)
                    if left_distance <= above_distance and left_distance <= corner_distance:
                        prediction = left
                    elif above_distance <= corner_distance:
                        prediction = above
                    else:
                        prediction = upper_left
                row[index] = (row[index] + prediction) & 255
        for marker in counts:
            pattern = marker if channels == 3 else marker + b"\xff"
            position = row.find(pattern)
            while position != -1:
                counts[marker] += position % channels == 0
                position = row.find(pattern, position + 1)
        previous = row
    return width, height, counts


def audio_recording(path: Path) -> list[dict]:
    records = [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines()]
    require(len(records) >= 3 and all(isinstance(record, dict) for record in records),
            f"{path}: incomplete audio recorder output")
    ready, *endpoints, done = records
    require(ready == {"event": "ready", "endpoints": len(endpoints), "tone_hz": 440}
            and type(ready["endpoints"]) is int and type(ready["tone_hz"]) is int
            and done == {"event": "done"}, f"{path}: invalid 440 Hz recorder boundaries")
    integers = ("index", "sample_frames", "windows", "tone_windows", "discontinuities")
    for index, record in enumerate(endpoints):
        require(set(record) == {"event", *integers, "peak_tone"} and record["event"] == "endpoint"
                and all(type(record[key]) is int and record[key] >= 0 for key in integers)
                and record["index"] == index,
                f"{path}: invalid endpoint record {index}")
        require(record["tone_windows"] <= record["windows"] <= record["sample_frames"]
                and record["discontinuities"] == 0,
                f"{path}: incomplete or inconsistent endpoint {index} coverage")
        peak = record["peak_tone"]
        require(type(peak) in (int, float) and math.isfinite(peak) and 0 <= peak <= 2
                and (record["windows"] > 0 or peak == 0)
                and (record["tone_windows"] == 0 or peak >= 0.02),
                f"{path}: invalid peak for endpoint {index}")
    return endpoints


def check_evidence(suite: Suite) -> None:
    evidence = suite.evidence
    if evidence is None:
        suite.skip_case("observed-dpi", "No independent Windows DPI observation was supplied")
        suite.skip_case("guarded-tone", "No paired guest WASAPI loopback recordings were supplied")
        return

    dpi_path = evidence / "senses-dpi.json"
    if dpi_path.exists():
        dpi = json.loads(dpi_path.read_text(encoding="utf-8-sig"))
        require(isinstance(dpi, dict) and set(dpi) == {"mode", "expectedDpi", "observedDpi"}
                and dpi["mode"] == suite.mode and type(dpi["expectedDpi"]) is int
                and type(dpi["observedDpi"]) is int and dpi["expectedDpi"] in (96, 192)
                and dpi["observedDpi"] == dpi["expectedDpi"],
                f"Invalid or mismatched independent DPI observation: {dpi!r}")
    else:
        suite.skip_case("observed-dpi", "senses-dpi.json is missing")

    audio_path = evidence / "senses-audio.json"
    control_path = evidence / "senses-audio-control.jsonl"
    guarded_path = evidence / "senses-audio-guarded.jsonl"
    paths = (audio_path, control_path, guarded_path)
    if not any(path.exists() for path in paths):
        suite.skip_case("guarded-tone", "No paired guest WASAPI loopback recordings were supplied")
        return
    require(all(path.is_file() for path in paths), "Audio evidence requires all three senses-audio files")
    manifest = json.loads(audio_path.read_text(encoding="utf-8-sig"))
    expected = {
        "mode": suite.mode,
        "fixture": TITLE,
        "action": "Play Tone",
        "sameEndpointInventoryAndRoute": True,
        "allUserEndpointsRecorded": True,
        "bothActionsAfterReadyBeforeDone": True,
        "controlledPlaybackOnly": True,
        "guardedLaunchAudio": "silent",
        "controlRecorderExit": 0,
        "guardedRecorderExit": 0,
    }
    require(isinstance(manifest, dict) and set(manifest) == {*expected, "controlToneEndpointIndex"}
            and all(type(manifest[key]) is type(value) and manifest[key] == value
                    for key, value in expected.items()),
            f"Invalid audio prerequisites: {manifest!r}")
    control = audio_recording(control_path)
    guarded = audio_recording(guarded_path)
    require(len(control) == len(guarded), "Render endpoint inventory changed between recordings")
    tone_endpoint = manifest["controlToneEndpointIndex"]
    require(type(tone_endpoint) is int and 0 <= tone_endpoint < len(control),
            f"Invalid control tone endpoint index: {tone_endpoint!r}")
    require(control[tone_endpoint]["tone_windows"] >= 3,
            "Positive control did not detect the 440 Hz fixture tone on its documented endpoint")
    require(all(record["tone_windows"] == 0 for record in guarded),
            f"Guarded fixture tone reached user output: {guarded!r}")


def run(suite: Suite) -> None:
    """Observe state changes from UIA, physical-coordinate clicks and text entry."""
    if suite.fixture.name.casefold() != "backstagewin32fixture.exe":
        raise SuiteSkip("The senses suite requires the Backstage Win32 fixture executable")
    check_evidence(suite)
    launch = suite.launch()
    pid = launch["pid"]

    def command(verb, *args):
        return suite.json(verb, "--pid", str(pid), *args)

    def find(role, title):
        result = command("find", "--role", role, "--text", title)
        elements = result["elements"]
        require(result["pid"] == pid and result["count"] == len(elements),
                f"Invalid UIA search result for {title}: {result!r}")
        return next((element for element in elements if element["role"] == role
                     and element.get("title") == title and element["ref"]), None)

    def element(role, title):
        return suite.eventually(lambda: find(role, title), f"fixture {role} {title!r}")

    def counter(value):
        result = command("wait", "--text", f"Counter: {value}", "--timeout", "5")
        require(result["ok"] is True and result["element"]["title"] == f"Counter: {value}",
                f"Fixture did not report exactly Counter: {value}: {result!r}")

    def input_command(verb, *args, routes=None):
        result = command(verb, *args)
        require(result["ok"] is True
                and result.get("via") in {"uia", "message", "posted", "in-process", "real"}
                and result.get("delivery") in {"queued", "confirmed"},
                f"Invalid {verb} delivery: {result!r}")
        if routes is not None:
            require(result["via"] in routes, f"Unexpected {verb} route: {result!r}")
        if result["via"] == "posted":
            require(result["delivery"] == "queued", f"Posted {verb} claimed delivery: {result!r}")
        return result

    selected = element("button", "Increment")
    counter(0)
    tree = command("tree", "--json")
    require(tree["pid"] == pid and any(node.get("ref") == selected["ref"] for node in tree["elements"]),
            "Fixture increment ref is absent from the UIA tree")
    edits = command("find", "--role", "edit")["elements"]
    require(any(edit["role"] == "edit" and not edit.get("title") and "value" not in edit
                for edit in edits),
            f"The fixture's password edit was missing or exposed its fields: {edits!r}")
    require(not command("find", "--role", "edit", "--text", "Password")["elements"],
            "The password edit matched a text search")
    for item in ("Alpha", "Beta", "Gamma"):
        element("listitem", item)
    windows = command("windows")
    require(windows["pid"] == pid, f"Wrong fixture windows: {windows!r}")
    primary = next((item for item in windows["windows"] if item["title"] == TITLE), None)
    require(primary is not None and primary["ref"], "Fixture main window is missing")

    def capture(name, scale, color):
        path = suite.output / f"senses-{name}.png"

        def matching():
            path.unlink(missing_ok=True)
            args = ("--scale", str(scale)) if scale != 1 else ()
            result = command("screenshot", "--window", primary["ref"], "-o", str(path), *args)
            require(Path(result["path"]).resolve() == path.resolve() and path.is_file(),
                    f"Screenshot did not write {path}: {result!r}")
            width, height, counts = png_markers(path)
            require((result["width"], result["height"]) == (width, height)
                    and result["scale"] == scale and result.get("mode") == suite.mode
                    and all(type(result["origin"][axis]) is int for axis in ("x", "y")),
                    f"Incorrect capture geometry: {result!r}")
            if counts[color] >= 64 and all(count == 0 for marker, count in counts.items() if marker != color):
                return result
            return None

        return suite.eventually(matching, f"{name} capture with only the fixture's #{color.hex()} marker")

    baseline = capture("initial", 1, PINK)
    input_command("press", selected["ref"], routes={"uia"})
    counter(1)
    scaled = capture("scaled", 2, GREEN)
    require(scaled["origin"] == baseline["origin"]
            and all(scaled[axis] == baseline[axis] * 2 for axis in ("width", "height")),
            f"Capture bounds changed when resampling: {baseline!r}, {scaled!r}")

    pointer_routes = {"real"} if suite.mode == "isolated" else {"message", "posted", "in-process"}
    for shot, count in ((baseline, 2), (scaled, 3)):
        frame = element("button", "Increment")["frame"]
        require(frame["w"] > 0 and frame["h"] > 0, f"No clickable fixture button: {frame!r}")
        points = [frame[axis] + frame[size] // 2 for axis, size in (("x", "w"), ("y", "h"))]
        for point, axis, dimension in zip(points, ("x", "y"), ("width", "height")):
            image_pixel = (point - shot["origin"][axis]) * shot["scale"]
            require(0 <= image_pixel < shot[dimension],
                    f"Fixture's UIA point {points!r} lies outside capture {shot!r}")
        input_command("click", *(str(point * shot["scale"]) for point in points), "--scale",
                      str(shot["scale"]), routes=pointer_routes)
        counter(count)

    input_command("action", element("button", "Increment")["ref"], "invoke", routes={"uia"})
    counter(4)
    capture("final", 1, PINK)

    def text_value(value):
        def matches():
            field = find("edit", "Text")
            return field and field.get("value", "") == value

        suite.eventually(matches, f"fixture edit value {value!r}")

    field = element("edit", "Text")["ref"]
    input_command("set", field, "initial fixture value", routes={"uia"})
    text_value("initial fixture value")
    if suite.mode == "display":
        input_command("set", field, "", routes={"uia"})
        text_value("")
    input_command("focus", field)
    if suite.mode == "isolated":
        input_command("key", "ctrl+a", routes={"real"})
    value = "senses fixture café"
    result = input_command("type", value, routes=pointer_routes)
    require(result["chars"] == len(value), f"Unexpected typed character count: {result!r}")
    text_value(value)

    input_command("menu", "Fixture > Open Second Window")
    element("window", "Second Window")
    input_command("press", element("button", "Open Dialog")["ref"], routes={"uia"})
    element("window", "Fixture Dialog")
    input_command("press", element("button", "OK")["ref"], routes={"uia"})
    closed = command("wait", "--text", "Fixture Dialog", "--gone", "--timeout", "5")
    require(closed["ok"] is True and closed["element"] == {"gone": True},
            f"Fixture dialog remained open: {closed!r}")
