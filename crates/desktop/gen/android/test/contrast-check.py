#!/usr/bin/env python3
"""Static contrast regression for the Android setup screens (4.04: >= 4.5:1).

Parses the light and night palettes and checks every text/background pair the
setup screens actually paint. Exits 1 when a pair fails.
"""
import pathlib
import re
import sys
import xml.etree.ElementTree as ET

RES = pathlib.Path(__file__).resolve().parents[1] / "app/src/main/res"


def palette(values_dir):
    root = ET.parse(values_dir / "colors.xml").getroot()
    return {c.get("name"): c.text.strip() for c in root.findall("color")}


def luminance(hexc):
    hexc = hexc.lstrip("#")
    chans = []
    for i in (0, 2, 4):
        c = int(hexc[i:i + 2], 16) / 255
        chans.append(c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4)
    r, g, b = chans
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def ratio(a, b):
    la, lb = sorted((luminance(a), luminance(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


def main():
    light = palette(RES / "values")
    night = palette(RES / "values-night")
    # (name, foreground color, background color) pairs as painted by the app.
    pairs = [
        ("error text on page background", "entropy_bad", "entropy_bg"),
        ("error text on result panel", "entropy_bad", "entropy_surface"),
        ("unencrypted warning on page background", "entropy_warn", "entropy_bg"),
        ("unencrypted warning on panel", "entropy_warn", "entropy_surface"),
        ("secondary text on page background", "entropy_text2", "entropy_bg"),
        ("secondary text on panel", "entropy_text2", "entropy_surface"),
        ("hint text on page background", "entropy_muted", "entropy_bg"),
        ("link/action text on page background", "entropy_accent", "entropy_bg"),
        ("primary button label on accent", "entropy_on_accent", "entropy_accent"),
        ("body text on page background", "entropy_text", "entropy_bg"),
    ]
    failures = []
    for name, fg, bg in pairs:
        for label, pal in (("light", light), ("night", night)):
            value = ratio(pal[fg], pal[bg])
            status = "OK " if value >= 4.5 else "FAIL"
            print(f"{status} {label} {name}: {value:.2f}:1")
            if value < 4.5:
                failures.append((label, name, value))
    # Non-text: focus indicator against the page background needs 3:1.
    for label, pal in (("light", light), ("night", light if False else night)):
        value = ratio(pal["entropy_focus"], pal["entropy_bg"])
        status = "OK " if value >= 3.0 else "FAIL"
        print(f"{status} {label} focus indicator on background: {value:.2f}:1")
        if value < 3.0:
            failures.append((label, "focus indicator", value))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())