# Unreleased

This file lists changes since [v0.5.3](v0.5.3.md). Copy it into the release notes of the next version.

- **Android:** **Check address** now refuses a controller address that does not serve the operator panel, and the app does not save it. A saved controller without a panel shows **Try again** and **Switch controller** in place of the raw API answer.
- **Android:** The controller page no longer has an empty area below its tab bar: the app now applies the system insets one time. The address bar and the **Not encrypted** line use less height.
- **Discovery:** A controller without `ENTROPY_WEB_DIR` no longer advertises itself with mDNS. If a separate proxy serves the panel, enter the address of the proxy. `ENTROPY_MDNS=1` still forces the advertisement.
