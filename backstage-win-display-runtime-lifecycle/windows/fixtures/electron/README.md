# Electron fixture

Run in a signed-in Windows 11 24H2 or later test session. Install the [current
Node.js LTS](https://nodejs.org/en/download) for x64 or ARM64 to match the
Electron architecture you want to test. From this directory run:

```powershell
npm ci
npm start
```

For direct test launches, run `node_modules\electron\dist\electron.exe` with the
absolute fixture directory as its argument. Chromium accessibility is enabled
on startup.

The main window is **Backstage Electron Fixture**. **Increment** changes
**Counter** from `Counter: 0` to `Counter: 1` and switches the upper-left marker
from `#EA34B9` to `#24C78F`. Every subsequent increment toggles the marker again.

**Text** is editable, **Password** is masked, and **Items** contains **Alpha**,
**Beta**, and **Gamma**. The **Fixture** menu and **Open Second Window** button
both open **Second Window**. **Open Dialog** opens **Fixture Dialog**, which has
a **Close** button. **Play Tone** plays a 440 Hz sine wave for 200 ms at 10% peak
amplitude. Playback starts only when the button is invoked.
