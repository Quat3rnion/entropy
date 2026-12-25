# Desktop and Android

Use a desktop package or the Android app as a client for a local or remote controller. A client does not remove controller-side access, policy, or sandbox limits.

1. Start the AppImage or Flatpak on Linux, run the Windows desktop installer, or install the Android APK. Verify the release file first. Expected result: the app opens its first-run setup screen.
2. Select local mode only when the app supports a local controller. Otherwise enter the trusted controller URL and connect. Expected result: the app opens the selected controller. Enter the address that serves the panel. A controller serves it only when `ENTROPY_WEB_DIR` is set; with a separate proxy, use the address of the proxy. The apps refuse a controller address without a panel.
3. Create or use an owner account before you expose a new controller. Expected result: the panel shows an authenticated user.
4. Add a remote model provider for local desktop or Android mode. Expected result: chat and model work can use that provider.
5. Check the platform limits before you run a card. Expected result: you know which checks and tools are available on that client.

When the panel has loaded, the Linux desktop app removes the system title bar and the panel header becomes the title bar. While the panel loads, after a load error, and with an older controller panel, the system title bar stays. In the panel header:

- Drag an empty part of the header to move the window. Double-click it to maximize or restore the window.
- Use the minimize, maximize, and close buttons at the right end of the header. Close hides the window to the tray, or quits when the app uses a local controller or desktop portals.
- Drag a window edge to resize the window.
- When a newer release is available, the header shows an **Update** button. It opens **Control Center → Updates**, which shows the installed desktop app version, the release notes link, and **Check now**.

In the Linux desktop app, interactive agent pages and plugin panels do not run their scripts. Open the panel in a browser to use them.

The panel can send only these window commands to the app, and only from the controller URL that you connected to.

The AppImage can run a bundled controller on Linux. The Flatpak's local mode cannot start worker sandboxes; use a remote controller for agent runs. Android local mode uses SQLite and a remote model provider. It cannot run local shell or check tools, and its local listener is private to the app.

The Windows desktop app needs the Microsoft Edge WebView2 Evergreen runtime. The installer checks for it and stops when it is missing. The executables are not signed. Worker runs use native PowerShell inside a per-launch AppContainer. A project can choose WSL2 worker execution with bubblewrap instead. Browser automation was verified with Chrome for Testing 159; Edge CDP is not verified. On Windows, key files use DPAPI and bind to the current user account. Uninstall keeps the saved controller choice and the controller data.

The Android release has no local state backup or restore command. Export needed review patches before you uninstall. These patches are not full backups. For remote mode, back up the controller on its host.

See [Use Entropy on Android](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md#use-entropy-on-android) and [INSTALL.md](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md) for platform setup and verification steps.
