const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

function ownedYieldRequest() {
  const delegation = process.argv.find(value => value.startsWith('--backstage-delegate-request='));
  const argument = delegation || process.argv.find(value => value.startsWith('--backstage-yield-request='));
  if (!argument || process.platform !== 'win32') return;
  const request = argument.slice(argument.indexOf('=') + 1);
  const expectedPath = delegation
    ? /^C:\\BackstageE0\\senses-electron-delegate(?:-v[23])?-results\\run-[a-f0-9]{32}\\electron-uia-invoke\\fixture-delegate\.json$/i
    : /^C:\\BackstageE0\\senses-framework-yield-results\\run-[a-f0-9]{32}\\electron-uia-invoke\\fixture-yield\.json$/i;
  if (expectedPath.test(request)) return { path: request, delegation: Boolean(delegation) };
}

const ownedRequest = ownedYieldRequest();
let startupReceipt;
if (ownedRequest?.delegation) {
  try {
    startupReceipt = fs.openSync(path.join(path.dirname(ownedRequest.path), 'fixture-startup.jsonl'), 'wx');
  } catch {
    // The probe still owns the independent startup deadline and result.
  }
}

function closeStartupReceipt() {
  if (startupReceipt === undefined) return;
  try {
    fs.closeSync(startupReceipt);
  } catch {
    // The case log is diagnostic. A write failure must not change startup.
  }
  startupReceipt = undefined;
}

function recordStartup(stage, details) {
  if (startupReceipt === undefined) return;
  const uptimeMs = Math.floor(process.uptime() * 1000);
  try {
    fs.writeSync(startupReceipt, JSON.stringify({ stage, pid: process.pid, uptimeMs, ...details }) + '\n');
  } catch {
    closeStartupReceipt();
  }
}

function recordWindowStartup(stage, window) {
  if (startupReceipt === undefined) return;
  try {
    recordStartup(stage, {
      hwnd: window.getNativeWindowHandle().readBigUInt64LE().toString(),
      visible: window.isVisible(),
      title: window.getTitle(),
    });
  } catch {
    recordStartup(stage, { observed: false });
  }
}

recordStartup('main-entered', {
  arch: process.arch,
  electron: process.versions.electron,
  node: process.versions.node,
  modules: process.versions.modules,
  napi: process.versions.napi,
});
const { app, BrowserWindow, Menu } = require('electron');
recordStartup('electron-api-loaded');

const secondWindowPath = path.join(__dirname, 'second.html');
const secondWindowURL = pathToFileURL(secondWindowPath).href;
let secondWindow;

function allowOwnedYield(main) {
  if (!ownedRequest) return;
  const { path: request, delegation } = ownedRequest;
  const deadline = Date.now() + 20000;
  const poll = setInterval(() => {
    if (Date.now() >= deadline || main.isDestroyed()) {
      clearInterval(poll);
      return;
    }
    let message;
    try {
      message = JSON.parse(fs.readFileSync(request, 'utf8'));
    } catch {
      return;
    }
    clearInterval(poll);
    const handle = main.getNativeWindowHandle().readBigUInt64LE().toString();
    if (message.pid !== process.pid || message.hwnd !== handle ||
        !/^[a-f0-9]{32}$/.test(message.nonce) || !main.isFocused()) return;
    if (delegation) {
      if (!require('./delegate.node').delegate(main.getNativeWindowHandle(), JSON.stringify(message))) return;
    } else {
      main.hide();
      main.showInactive();
    }
    fs.writeFileSync(request + '.ack', JSON.stringify(message), { flag: 'wx' });
  }, 25);
  poll.unref();
}

function showSecondWindow(owner) {
  if (secondWindow) {
    secondWindow.focus();
    return;
  }

  secondWindow = new BrowserWindow({
    parent: owner,
    width: 380,
    height: 210,
    title: 'Second Window',
  });
  secondWindow.removeMenu();
  secondWindow.on('closed', () => {
    secondWindow = null;
  });
  secondWindow.loadFile(secondWindowPath);
}

let startupPhase = 'app-ready';
app.whenReady().then(async () => {
  recordStartup('app-ready');
  startupPhase = 'enable-accessibility';
  recordStartup('enable-accessibility');
  app.accessibilitySupportEnabled = true;

  startupPhase = 'create-window';
  recordStartup('create-window');
  const main = new BrowserWindow({
    width: 640,
    height: 620,
    title: 'Backstage Electron Fixture',
  });
  recordWindowStartup('window-created', main);
  startupPhase = 'configure-window';
  main.setMenu(Menu.buildFromTemplate([{
    label: 'Fixture',
    submenu: [{
      label: 'Open Second Window',
      click: () => showSecondWindow(main),
    }],
  }]));
  main.webContents.setWindowOpenHandler(({ url }) => {
    if (url === secondWindowURL) showSecondWindow(main);
    return { action: 'deny' };
  });
  startupPhase = 'load-fixture';
  recordStartup('load-fixture');
  const loading = main.loadFile(path.join(__dirname, 'index.html'));
  allowOwnedYield(main);
  await loading;
  recordWindowStartup('fixture-loaded', main);
  closeStartupReceipt();
}).catch(error => {
  const code = typeof error?.code === 'string' && /^[A-Z0-9_]{1,64}$/.test(error.code) ? error.code : undefined;
  recordStartup('startup-failed', { phase: startupPhase, code });
  closeStartupReceipt();
  console.error('Electron fixture startup failed in ' + startupPhase, code || '');
  app.exit(1);
});

app.on('window-all-closed', () => app.quit());
