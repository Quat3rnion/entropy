# Desktop and Android

Use a desktop package or the Android app as a client for a local or remote controller. A client does not remove controller-side access, policy, or sandbox limits.

1. Start the AppImage or Flatpak on Linux, or install the Android APK. Verify the release file first. Expected result: the app opens its first-run setup screen.
2. Select local mode only when the app supports a local controller. Otherwise enter the trusted controller URL and connect. Expected result: the app opens the selected controller.
3. Create or use an owner account before you expose a new controller. Expected result: the panel shows an authenticated user.
4. Add a remote model provider for local desktop or Android mode. Expected result: chat and model work can use that provider.
5. Check the platform limits before you run a card. Expected result: you know which checks and tools are available on that client.

The AppImage can run a bundled controller on Linux. The Flatpak's local mode cannot start worker sandboxes; use a remote controller for agent runs. Android local mode uses SQLite and a remote model provider. It cannot run local shell or check tools, and its local listener is private to the app.

The Android release has no local state backup or restore command. Export needed review patches before you uninstall. These patches are not full backups. For remote mode, back up the controller on its host.

See [Use Entropy on Android](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md#use-entropy-on-android) and [INSTALL.md](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md) for platform setup and verification steps.
