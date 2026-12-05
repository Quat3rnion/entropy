# Install

Choose a distribution that matches where you plan to run Entropy. The pre-release has five formats. All release packages use SQLite.

1. Use the container image for a Linux controller service. Keep its state on a persistent volume and publish the listener on loopback or behind a trusted HTTPS reverse proxy. Expected result: the controller can restart without losing its state.
2. Use the AppImage for a Linux desktop. It can run a local controller or connect to a remote controller. Expected result: the desktop opens the setup screen.
3. Use the Flatpak bundle for a Linux desktop. It can connect to a remote controller; its local mode cannot start worker sandboxes. Expected result: the panel opens, but local agent runs need a separate controller.
4. Use the Linux tarball for a user or host install. It contains the controller, CLI, web panel, and install, backup, and restore scripts. Expected result: you can install the service on a Linux host.
5. Use the Android APK on Android 7.0 or later with ARM64 or x86-64. Local mode uses SQLite and a remote model provider. It cannot use local shell or check tools. Expected result: the app opens in phone-local mode or connects to a remote controller.

Verify the tag and release files before installation. Keep signing keys and private credentials out of the project checkout. Set up the first owner on loopback. Turn sign-in on in **Control Center → Access** and check that a signed-out browser asks you to sign in before you expose the controller on a shared network.

This page summarizes package choices. Use the [release install guide](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md) for exact verification, install, health, sign-in, backup, and restore steps. Use [source install guidance](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md) for a Linux source build or an advanced controller setup.
