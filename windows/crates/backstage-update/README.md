# Local Windows update verification

`backstage-update` verifies a local bundle and stages a copy of its native
installer. The command prints one JSON object with the selected version,
architecture, SHA-256, and absolute staging path. Failures print a diagnostic
and return a nonzero exit code.

```text
backstage-update.exe stage <bundle-dir> <staging-dir>
backstage-update.exe stage-fixture <test-public-key> <bundle-dir> <staging-dir>
```

The `stage` command uses the public Ed25519 key compiled from the Mac app's
tracked `SUPublicEDKey` in `Tools/make-app.sh`. Cargo rebuilds the verifier if
that script changes. `stage-fixture` accepts a local fixture key file with
the standard padded Base64 encoding of its 32 raw bytes.

Use a staging directory you control. The command creates the staged file
without replacing any existing path. On macOS or Linux, append `x64` or
`arm64` to either command. On Windows the command selects the native
architecture, including when it runs under emulation.

The bundle directory contains these files:

- `appcast-windows.xml`, the local copy of the Windows RSS appcast.
- `manifest.json`, the exact UTF-8 bytes that were signed.
- `manifest.json.sig`, the standard padded Base64 encoding of the raw
  64-byte Ed25519 signature over `manifest.json`.
- `Backstage-<version>-<architecture>.exe` for each architecture offered.
  The updater derives that filename from signed fields.

The schema uses a single version for the bundle and one entry per offered
architecture. This example uses placeholders for the digest and signature.

```json
{
  "schema": 1,
  "version": "0.2.0",
  "installers": [
    {
      "architecture": "x64",
      "size": 123456,
      "sha256": "<64 lowercase hexadecimal digits>",
      "ed_signature": "<Base64 Ed25519 signature of the installer bytes>"
    }
  ]
}
```

The Windows appcast uses item-level `sparkle:version` and enclosure fields
`sparkle:os`, `sparkle:edSignature`, and `length`. The verifier requires
one enclosure matching the signed version, native architecture, installer
signature and length in a single RSS channel. Release enclosures must
declare an HTTPS URL. The fixture command also accepts the signed
installer's filename as a relative URL. The updater stages the local file
named by the signed manifest independently of the enclosure URL. It ignores
installer arguments.
See the [WinSparkle publishing guide](https://winsparkle.org/guides/publishing-updates/).

The same key signs both files. The manifest is limited to 64 KiB and the
installer to 128 MiB. The version must use three canonical decimal components
from 0 through 65535 and must exceed the updater's compiled workspace version.
The selected installer must match the signed length and SHA-256 and have a
PE32+ executable header for the selected architecture. The staged copy comes
from the exact bytes checked for all three properties and the installer
signature.

`cargo test --manifest-path windows/Cargo.toml -p backstage-update --locked`
runs the executable against short-lived, locally generated signing keys and
fixture bundles. Windows tests select the host's native architecture. On macOS
and Linux the successful staging test covers both choices.

The current commands consume downloaded files and stop at staging. Product
updates still require WinSparkle runtime integration and a qualified installer
handoff coordinated with daemon shutdown and driver replacement.
