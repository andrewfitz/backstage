const { app, BrowserWindow, Menu } = require('electron');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const secondWindowPath = path.join(__dirname, 'second.html');
const secondWindowURL = pathToFileURL(secondWindowPath).href;
let secondWindow;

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
});

app.on('window-all-closed', () => app.quit());
