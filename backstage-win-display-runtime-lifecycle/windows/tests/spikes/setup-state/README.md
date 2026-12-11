# Windows setup state evidence

Capture comparable state before and after a Windows Backstage install, repair, upgrade, uninstall, or rollback. Use an elevated native Windows PowerShell 5.1 session on the dedicated Windows 11 test guest. The recorder verifies the guest name, MachineGuid, and distinct NIC MAC against pins obtained when the guest was provisioned. The same loaded test-user SID and collector SID must be present on both snapshots. The loaded user can differ from the elevated collector.

The recorder queries only state and writes a new JSON artifact plus its DISM trace in the evidence directory. The checker runs offline with Python 3.10 or newer. DISM supplies staged third-party driver inventory, PnP supplies present and phantom device instances, and WTS supplies the child-session flag. [DISM driver inventory](https://learn.microsoft.com/en-us/powershell/module/dism/get-windowsdriver) · [PnP device properties](https://learn.microsoft.com/en-us/powershell/module/pnpdevice/get-pnpdeviceproperty) · [WTS child-session state](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsischildsessionsenabled)

## Select owned state

Create `selection.json` in a new guest evidence directory. Replace these example values with the exact installer registry subkey, selected install directory, driver identifiers from the INF and device registration, and signer subject prefix. Use the same selection for every capture in one trial. Include any old and new uninstall subkey names that an upgrade can leave behind. Preserve a trailing separator in the device instance prefix and a delimiter in the test-signer prefix.

```json
{
  "installDirectory": "C:\\Program Files\\Backstage",
  "uninstallKeys": ["Backstage_is1"],
  "deviceInstancePrefix": "ROOT\\DISPLAY\\",
  "hardwareId": "ROOT\\BackstageDisplay",
  "driverInf": "BackstageDisplay.inf",
  "driverProvider": "Backstage",
  "signerSubjectPrefix": "CN=Backstage Display Test ",
  "pathAliases": ["%ProgramFiles%\\Backstage"]
}
```

The names above illustrate the schema. The final installer and driver packaging must provide the actual identifiers. The optional `pathAliases` list names equivalent install directory spellings the installer may write as a single PATH segment. The recorded PATH values themselves retain their raw text and registry type.

## Record separate stages

Run from the repository root. Pass guest pins and the target profile SID from the test setup. A loaded user hive is required for the per-user registry evidence.

```powershell
$recorder = '.\windows\tests\spikes\setup-state\Record-SetupState.ps1'
$trial = 'C:\BackstageEvidence\setup-trial'
$scope = @{
    ExpectedComputerName = 'GUEST-NAME'
    ExpectedMachineGuid = 'GUEST-GUID'
    ExpectedMacAddress = 'GUEST-MAC'
    ProfileSid = 'PROFILE-SID'
    Selection = Join-Path $trial 'selection.json'
}
& $recorder @scope -Stage before -OutputPath (Join-Path $trial 'before.json')
# Capture installed.json, repaired.json, upgraded.json and uninstalled.json after those separate test steps finish.
& $recorder @scope -Stage installed -OutputPath (Join-Path $trial 'installed.json')
```

Take each snapshot after its test operation has settled and before other installer work starts. Use a new file for each stage. Preserve the artifacts outside version control because they contain guest identifiers and registry paths.

Each snapshot records the selected uninstall subtrees in both machine and loaded-profile registry views, machine and profile PATH, the profile's `Backstage` Run value and exact default-home task XML, and the child-session flag or its query error. For the product driver, it records present and phantom devnodes, INF binding, problem code, staged packages and package file hashes. Signer evidence covers matching certificates in the machine and collector account's Root, Trusted Publishers, and Personal stores, including private-key association. The snapshot also records install directory existence and the hash of the owned `%ProgramData%\Backstage\machine.json`.

## Compare the artifacts

```powershell
$check = '.\windows\tests\spikes\setup-state\check.py'
python $check installed "$trial\before.json" "$trial\installed.json" --driver --isolated
python $check repair "$trial\installed.json" "$trial\repaired.json" --driver --isolated
python $check upgrade "$trial\repaired.json" "$trial\upgraded.json" --driver --isolated --version 1.1
python $check restored "$trial\before.json" "$trial\uninstalled.json"
```

Use `diff` for a report of all captured changes. `installed` requires a clean baseline, one machine uninstall entry, one new machine PATH segment, and the requested component state. Pass `--driver` when display installation is expected and `--isolated` when child sessions should be enabled. Without `--isolated`, `installed` requires the baseline flag to be preserved. Pass `--task` after first run when the default task is expected and `--run-entry` when Backstage should start at sign-in. `repair` requires the selected state to remain exactly equal. `upgrade` requires a new version, preserved device identity and component choices, and a new sole signer when the package changes. `restored` requires exact equality with the baseline, including the PATH value type, devnode inventory, driver store, and certificate stores. For a failed upgrade, compare the post-rollback capture to the last good installed capture.

Each check prints JSON with `ok`, its evidence source, and the captured differences. Exit 1 indicates an assertion or input failure. The `diff` command reports differences without asserting equality. `restored` and the install assertions require an observed WTS flag. A query error remains available for diagnostics.

## Pending live coverage

The shipped installer, installed package identifiers, independent installer exit and step-failure evidence, same-profile first-run and rollback trials, and a two-user test remain pending. Separate live tests cover device rendering, boot policy, removal of orphaned private-key containers, installed file hashes outside the driver package, and second-profile cleanup. Run separate trials for each supported architecture, mode choice, and failure stage.

Run the portable synthetic checks from the repository root with `python -B -m unittest discover -s windows/tests/spikes/setup-state -v`. They exercise the checker without running Windows or an installer.
