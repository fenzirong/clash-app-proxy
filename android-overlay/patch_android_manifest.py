#!/usr/bin/env python3
"""Idempotently patch a Tauri-generated AndroidManifest.xml for the Clash VPN overlay.

The Tauri template declares no VPN service and leaves `extractNativeLibs` unset,
so the bundled `libmihomo.so` / `libhev-socks5-tunnel.so` would never be unpacked
and `VpnService` would never be bindable. This script adds exactly what is missing
and is safe to re-run: it never duplicates a permission, service, intent-filter or
property, and leaves unrelated nodes untouched.

Usage:
    python3 android-overlay/patch_android_manifest.py <path/to/AndroidManifest.xml> [service-name]
"""

from __future__ import annotations

import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

ANDROID_NS = "http://schemas.android.com/apk/res/android"

REQUIRED_PERMISSIONS = (
    "android.permission.INTERNET",
    "android.permission.FOREGROUND_SERVICE",
    "android.permission.FOREGROUND_SERVICE_SPECIAL_USE",
    "android.permission.QUERY_ALL_PACKAGES",
    "android.permission.POST_NOTIFICATIONS",
)

DEFAULT_SERVICE_NAME = ".ClashVpnService"
VPN_ACTION = "android.net.VpnService"
BIND_VPN_PERMISSION = "android.permission.BIND_VPN_SERVICE"
SPECIAL_USE_PROPERTY = "android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE"

_NS_PREFIX_RE = re.compile(r'xmlns:([A-Za-z0-9_.\-]+)="([^"]+)"')


def _a(local: str) -> str:
    """Fully-qualified attribute name in the android namespace."""
    return f"{{{ANDROID_NS}}}{local}"


def _local(tag: str) -> str:
    """Strip the `{namespace}` prefix from an ElementTree tag."""
    return tag.rsplit("}", 1)[-1] if "}" in tag else tag


def register_namespaces(raw: str) -> None:
    """Preserve every `xmlns:` prefix the original document declared."""
    for prefix, uri in _NS_PREFIX_RE.findall(raw):
        if prefix == "xml":
            continue
        try:
            ET.register_namespace(prefix, uri)
        except ValueError:
            pass
    ET.register_namespace("android", ANDROID_NS)


def find_child(parent: ET.Element, local_name: str) -> "ET.Element | None":
    for child in list(parent):
        if _local(child.tag) == local_name:
            return child
    return None


def ensure_permission(root: ET.Element, permission: str) -> bool:
    for child in list(root):
        if _local(child.tag) != "uses-permission":
            continue
        if child.get(_a("name")) == permission:
            return False

    # aapt2 expects the permission block ahead of <application>, so insert there
    # instead of appending (appending after <application> trips manifest lint).
    insert_at = len(root)
    for index, child in enumerate(list(root)):
        if _local(child.tag) == "application":
            insert_at = index
            break
    root.insert(insert_at, ET.Element("uses-permission", {_a("name"): permission}))
    return True


def ensure_application(root: ET.Element) -> ET.Element:
    app = find_child(root, "application")
    if app is None:
        raise SystemExit("error: <application> element not found in AndroidManifest.xml")
    return app


def ensure_service(app: ET.Element, service_name: str) -> "tuple[ET.Element, bool]":
    for child in list(app):
        if _local(child.tag) == "service" and child.get(_a("name")) == service_name:
            return child, False

    service = ET.SubElement(
        app,
        "service",
        {
            _a("name"): service_name,
            _a("permission"): BIND_VPN_PERMISSION,
            _a("exported"): "false",
            _a("foregroundServiceType"): "specialUse",
        },
    )
    return service, True


def ensure_intent_filter(service: ET.Element) -> bool:
    for child in list(service):
        if _local(child.tag) != "intent-filter":
            continue
        for action in list(child):
            if _local(action.tag) == "action" and action.get(_a("name")) == VPN_ACTION:
                return False
    intent_filter = ET.SubElement(service, "intent-filter")
    ET.SubElement(intent_filter, "action", {_a("name"): VPN_ACTION})
    return True


def ensure_special_use_property(service: ET.Element) -> bool:
    for child in list(service):
        if _local(child.tag) == "property" and child.get(_a("name")) == SPECIAL_USE_PROPERTY:
            return False
    ET.SubElement(
        service,
        "property",
        {_a("name"): SPECIAL_USE_PROPERTY, _a("value"): "vpn"},
    )
    return True


def patch(manifest_path: Path, service_name: str = DEFAULT_SERVICE_NAME) -> "list[str]":
    raw = manifest_path.read_text(encoding="utf-8")
    register_namespaces(raw)

    root = ET.fromstring(raw)
    if _local(root.tag) != "manifest":
        raise SystemExit(f"error: root element is <{_local(root.tag)}>, expected <manifest>")

    changes: "list[str]" = []

    for permission in REQUIRED_PERMISSIONS:
        if ensure_permission(root, permission):
            changes.append(f"+ uses-permission {permission}")

    app = ensure_application(root)

    for attribute, value in (("extractNativeLibs", "true"), ("usesCleartextTraffic", "true")):
        if app.get(_a(attribute)) != value:
            app.set(_a(attribute), value)
            changes.append(f"~ application {attribute}={value}")

    service, created = ensure_service(app, service_name)
    if created:
        changes.append(f"+ service {service_name}")

    for attribute, value in (
        ("permission", BIND_VPN_PERMISSION),
        ("exported", "false"),
        ("foregroundServiceType", "specialUse"),
    ):
        if service.get(_a(attribute)) != value:
            service.set(_a(attribute), value)
            changes.append(f"~ service {attribute}={value}")

    if ensure_intent_filter(service):
        changes.append(f"+ intent-filter action {VPN_ACTION}")
    if ensure_special_use_property(service):
        changes.append(f"+ property {SPECIAL_USE_PROPERTY}=vpn")

    if hasattr(ET, "indent"):
        ET.indent(root, space="    ")

    body = ET.tostring(root, encoding="unicode")
    manifest_path.write_text(
        '<?xml version="1.0" encoding="utf-8"?>\n' + body + "\n",
        encoding="utf-8",
    )

    if not changes:
        changes.append("= manifest already up to date")

    return changes


def main(argv: "list[str]") -> int:
    if len(argv) < 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2

    manifest_path = Path(argv[1])
    service_name = argv[2] if len(argv) > 2 else DEFAULT_SERVICE_NAME

    if not manifest_path.is_file():
        print(f"error: {manifest_path} does not exist", file=sys.stderr)
        return 1

    for line in patch(manifest_path, service_name):
        print(line)
    print(f"Patched {manifest_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
