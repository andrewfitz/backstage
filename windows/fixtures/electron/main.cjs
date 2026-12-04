const { app, BrowserWindow, Menu } = require('electron');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const secondWindowPath = path.join(__dirname, 'second.html');
const secondWindowURL = pathToFileURL(secondWindowPath).href;
let secondWindow;

function allowOwnedYield(main) {
  const argument = process.argv.find(value => value.startsWith('--backstage-yield-request='));
  if (!argument || process.platform !== 'win32') return;
  const request = argument.slice('--backstage-yield-request='.length);
  if (!/^C:\\BackstageE0\\senses-framework-yield-results\\run-[a-f0-9]{32}\\electron-uia-invoke\\fixture-yield\.json$/i.test(request)) return;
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
    main.hide();
    main.showInactive();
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

app.whenReady().then(() => {
  app.accessibilitySupportEnabled = true;

  const main = new BrowserWindow({
    width: 640,
    height: 620,
    title: 'Backstage Electron Fixture',
  });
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
  main.loadFile(path.join(__dirname, 'index.html'));
  allowOwnedYield(main);
});

app.on('window-all-closed', () => app.quit());
