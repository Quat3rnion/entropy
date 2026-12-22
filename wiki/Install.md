# Install

Choose a distribution that matches where you plan to run Entropy. The pre-release has six formats. All release packages use SQLite.

1. Use the container image for a Linux controller service. Keep its state on a persistent volume and publish the listener on loopback or behind a trusted HTTPS reverse proxy. Expected result: the controller can restart without losing its state.
2. Use the AppImage for a Linux desktop. It can run a local controller or connect to a remote controller. Expected result: the desktop opens the setup screen.
3. Use the Flatpak bundle for a Linux desktop. It can connect to a remote controller; its local mode cannot start worker sandboxes. Expected result: the panel opens, but local agent runs need a separate controller.
4. Use the Linux tarball for a user or host install. It contains the controller, CLI, experiment worker, web panel, and install, backup, and restore scripts. Expected result: you can install the service on a Linux host.
5. Use the Android APK on Android 7.0 or later with ARM64 or x86-64. Local mode uses SQLite and a remote model provider. It cannot use local shell or check tools. Expected result: the app opens in phone-local mode or connects to a remote controller.
6. Use the Windows desktop installer on Windows x86-64. It needs the Microsoft Edge WebView2 Evergreen runtime. The executables are not signed. Expected result: the desktop opens the setup screen. Worker runs use native PowerShell inside a per-launch AppContainer. A project can choose WSL2 worker execution with bubblewrap instead. On Windows, key files use DPAPI and bind to the current user account.

The container image and the tarball contain the experiment worker and the CLI that registers it. The AppImage and the Flatpak contain the worker only. See [Experiment worker](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md#experiment-worker).

Verify the tag and release files before installation. Keep signing keys and private credentials out of the project checkout. Set up the first owner on loopback. Turn sign-in on in **Control Center → Access** and check that a signed-out browser asks you to sign in before you expose the controller on a shared network.

## Check for updates

Entropy checks for updates in the background after startup. The controller
checks the public GitHub release list at most once a day for automatic
checks. The list includes published pre-releases. You can also start a
manual check. Manual checks reuse a result from the past minute. Sign in
first if your controller requires sign-in.

In the web panel, open **Control Center → Updates**. In the terminal app,
press **?** for Help, then **u** to show the update status. Press **u** again for
a manual check. The Android app has separate update controls. The Linux
desktop app shows an **Update** button in the panel header when a newer
release is available. Select it to open **Control Center → Updates**.

The web panel reports its own version. The desktop and Android apps also
report their installed app version, which can differ from the panel on a
remote controller. Use the release link to read the notes. The check does
not download or install anything. If the check is unavailable, you can
continue to use Entropy.

This page summarizes package choices. Use the [release install guide](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md) for exact verification, install, health, sign-in, backup, and restore steps. Use [source install guidance](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md) for a Linux source build or an advanced controller setup.
