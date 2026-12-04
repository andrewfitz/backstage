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
PE32+ executable header for the selected architecture. The outer launcher
must contain exactly one standard Windows `VERSIONINFO` resource with
ID 1 and one numeric language. Its fixed file and product versions must
both equal the signed manifest version, with a fourth component of zero.
The native MSVC launcher build embeds this resource from its Cargo package
version. Rebuild older outer launchers to supply it. The staged copy comes
from the exact bytes verified for size, digest, signature, architecture,
and embedded version.

`cargo test --manifest-path windows/Cargo.toml -p backstage-update --locked`
runs the executable against short-lived, locally generated signing keys and
fixture bundles. Windows tests select the host's native architecture. On macOS
and Linux the successful staging test covers both choices.

On native x64 and ARM64 Windows, the 0.1.0 verifier staged the complete
0.1.1 app-files installer under an ephemeral test key. Both production-key
checks rejected the same manifest and left staging empty. The x64 upgrade
ran from the native staged path. The ARM64 upgrade used an independently
verified copy with the same SHA-256 as the staged file. [Native test log](../../docs/vm-log.md)

For an app-files installation, build the native updater and supply its
trusted build digest with `--updater-sha256` when composing the outer
package. Install with `/APPFILES=1` and invoke
`%ProgramFiles%\Backstage\backstage-update.exe` explicitly. The local
staging commands work without a WinSparkle DLL.
[Outer package instructions](../../installer/LAUNCHER.md)

On native ARM64 and x64, the installed `deb515e` verifier checked a local
0.1.1 fixture. The release-key command refused the fixture signature, and
the fixture-key command staged the exact installer for its architecture.
[Native test log](../../docs/vm-log.md)

## Manual WinSparkle staging

Windows also exposes a manual WinSparkle command.

```text
backstage-update.exe sparkle-stage <bundle-dir> <staging-dir>
```

Supply the appcast and signed manifest in the bundle directory. WinSparkle
downloads the installer from the Windows feed, and the callback re-verifies
the downloaded bytes against the already verified local release context.
The callback finishes staging synchronously before WinSparkle can reclaim its
download. It returns handled on success and the documented error code on
failure. WinSparkle's default installer execution is disabled because no
callback path returns the fallback code. Automatic checks are disabled.
[WinSparkle callback contract](https://winsparkle.org/c-api/callbacks/)

A qualified build must provide the lowercase SHA-256 of its reviewed native
WinSparkle DLL in `BACKSTAGE_WINSPARKLE_X64_SHA256` or
`BACKSTAGE_WINSPARKLE_ARM64_SHA256` at compile time. Package the corresponding
DLL beside the updater. The manual command requires that pinned SHA-256 and
native PE32+ DLL headers before loading the absolute path. This branch has
no pinned release DLL or live feed qualification. The manual command stages
only. Daemon shutdown, driver replacement and installer execution remain
outside the staging command.
