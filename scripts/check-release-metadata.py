#!/usr/bin/env python3
"""Verifies consistency and hygiene across RPV release packaging, site, and signing metadata."""

from __future__ import annotations

import argparse
import json
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

from release_links import COMPARISON_PAGES, RELEASES, pin_release_links, public_pages

PUBLISHER = "Pedro Guina Saltareli"
PRODUCT_GUID = "{6B0F2D4E-9A57-4C1B-8E3A-52D7C1A0F7E1}"
PRODUCT_CODE = f"{PRODUCT_GUID}_is1"
HOME_PATH_RE = re.compile(r"/home/[A-Za-z0-9._-]+/")
# The English page first: the translations must match its version, date and sizes.
SITE_PAGES = ["site/index.html", "site/pt-BR/index.html", "site/ja/index.html", "site/zh-CN/index.html"]
SPECS_RE = r'id="specs-heading">[^<(]*\(v([0-9.]+)\)'
RELEASE_DD_RE = r"<dd>v([0-9.]+) \(([0-9]{4}-[0-9]{2}-[0-9]{2})\)([^<]*<code>[^<]*</code>[^<]*)</dd>"
DOWNLOAD_LABEL_RE = re.compile(
    rf'<a\b[^>]*\bhref="{re.escape(RELEASES)}download/[^"/]+/'
    r'rpv-(?:setup\.exe|x86_64\.AppImage)"[^>]*>(.*?)</a>', re.S
)


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def req_match(pattern: str, text: str, label: str, errors: list[str], flags: int = 0) -> str | None:
    m = re.search(pattern, text, flags)
    if not m:
        errors.append(f"missing expected pattern ({label})")
        return None
    return m.group(1)


def check_all(root: Path) -> list[str]:
    errors: list[str] = []

    pkgbuild = (root / "packaging/linux/aur/PKGBUILD").read_text(encoding="utf-8")
    srcinfo = (root / "packaging/linux/aur/.SRCINFO").read_text(encoding="utf-8")
    appdata_raw = (root / "packaging/linux/rpv.appdata.xml").read_text(encoding="utf-8")
    desktop_raw = (root / "packaging/linux/rpv.desktop").read_text(encoding="utf-8")
    rpv_conf_raw = (root / "packaging/rpv.conf").read_text(encoding="utf-8")
    rpv_iss = (root / "packaging/windows/rpv.iss").read_text(encoding="utf-8")
    wg_ver = (root / "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.yaml").read_text(encoding="utf-8")
    wg_loc = (
        root / "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.locale.en-US.yaml"
    ).read_text(encoding="utf-8")
    wg_inst = (
        root / "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.installer.yaml"
    ).read_text(encoding="utf-8")
    site_pages = {rel: (root / rel).read_text(encoding="utf-8") for rel in SITE_PAGES}
    comparison_pages = {rel: (root / rel).read_text(encoding="utf-8") for rel in COMPARISON_PAGES}
    sitemap = (root / "site/sitemap.xml").read_text(encoding="utf-8")
    update_rs = (root / "crates/rpv/src/update.rs").read_text(encoding="utf-8")
    controls_rs = (root / "crates/rpv/src/controls.rs").read_text(encoding="utf-8")

    # 1. Version & release date consistency across packaging + site
    versions: dict[str, str | None] = {
        "PKGBUILD": req_match(r"(?m)^pkgver=([0-9.]+)$", pkgbuild, "PKGBUILD pkgver", errors),
        ".SRCINFO": req_match(r"(?m)^\tpkgver = ([0-9.]+)$", srcinfo, ".SRCINFO pkgver", errors),
        ".SRCINFO noextract": req_match(
            r"(?m)^\tnoextract = rpv-([0-9.]+)-x86_64\.AppImage$", srcinfo, ".SRCINFO noextract", errors
        ),
        ".SRCINFO source": req_match(
            r"(?m)^\tsource = rpv-([0-9.]+)-x86_64\.AppImage::https://github\.com/pedronalis/rpv/releases/download/v\1/rpv-x86_64\.AppImage$",
            srcinfo,
            ".SRCINFO source URL",
            errors,
        ),
        "winget version": req_match(r'(?m)^PackageVersion: "([0-9.]+)"$', wg_ver, "winget version", errors),
        "winget locale": req_match(r'(?m)^PackageVersion: "([0-9.]+)"$', wg_loc, "winget locale version", errors),
        "winget locale notes": req_match(
            r"(?m)^ReleaseNotesUrl: https://github\.com/pedronalis/rpv/releases/tag/v([0-9.]+)$",
            wg_loc,
            "winget ReleaseNotesUrl",
            errors,
        ),
        "winget installer": req_match(
            r'(?m)^PackageVersion: "([0-9.]+)"$', wg_inst, "winget installer version", errors
        ),
        "winget DisplayVersion": req_match(
            r'(?m)^\s+DisplayVersion: "([0-9.]+)"$', wg_inst, "winget DisplayVersion", errors
        ),
        "winget InstallerUrl": req_match(
            r"(?m)^\s+InstallerUrl: https://github\.com/pedronalis/rpv/releases/download/v([0-9.]+)/rpv-inno\.exe$",
            wg_inst,
            "winget InstallerUrl",
            errors,
        ),
    }

    dates: dict[str, str | None] = {
        "winget ReleaseDate": req_match(
            r"(?m)^ReleaseDate: ([0-9]{4}-[0-9]{2}-[0-9]{2})$", wg_inst, "winget ReleaseDate", errors
        ),
        "sitemap lastmod": req_match(
            r"<lastmod>([0-9]{4}-[0-9]{2}-[0-9]{2})</lastmod>", sitemap, "sitemap lastmod", errors
        ),
    }
    sizes: dict[str, list[str]] = {}
    for rel, html in site_pages.items():
        versions[f"{rel} specs heading"] = req_match(SPECS_RE, html, f"{rel} specs heading", errors)
        m_dd = re.search(RELEASE_DD_RE, html)
        if not m_dd:
            errors.append(f"missing expected pattern ({rel} release spec)")
        else:
            versions[f"{rel} release dd"] = m_dd.group(1)
            dates[f"{rel} release dd"] = m_dd.group(2)
            # pt-BR writes 49,0 MiB where the others write 49.0 MiB
            sizes[rel] = [n.replace(",", ".") for n in re.findall(r"([0-9]+[.,][0-9]) MiB", m_dd.group(3))]
    if len({tuple(v) for v in sizes.values()}) > 1:
        errors.append(f"release sizes differ between site languages: {sizes}")

    # Parse appdata XML
    try:
        app_xml = ET.fromstring(appdata_raw)
        rels = app_xml.findall("./releases/release")
        if not rels:
            errors.append("rpv.appdata.xml has no <release> entries")
        else:
            versions["appdata.xml"] = rels[0].attrib.get("version")
            dates["appdata.xml"] = rels[0].attrib.get("date")
        dev_name = app_xml.findtext("./developer/name")
        if dev_name != PUBLISHER:
            errors.append(f"rpv.appdata.xml developer name {dev_name!r} != {PUBLISHER!r}")
    except ET.ParseError as exc:
        errors.append(f"rpv.appdata.xml invalid XML: {exc}")

    # Parse each site page's JSON-LD
    for rel, html in (site_pages | comparison_pages).items():
        ld_match = re.search(
            r'<script type="application/ld\+json">\s*(\{.*?\})\s*</script>', html, re.S
        )
        if not ld_match:
            errors.append(f"{rel} missing application/ld+json block")
        else:
            try:
                ld = json.loads(ld_match.group(1))
                def _is_software_app(node: dict) -> bool:
                    t = node.get("@type")
                    return t == "SoftwareApplication" or (
                        isinstance(t, list) and "SoftwareApplication" in t
                    )

                app_node = next(
                    (n for n in ld.get("@graph", []) if _is_software_app(n)),
                    None,
                )
                if not app_node:
                    errors.append(f"{rel} JSON-LD missing SoftwareApplication")
                else:
                    versions[f"{rel} JSON-LD softwareVersion"] = app_node.get("softwareVersion")
                    dates[f"{rel} JSON-LD dateModified"] = app_node.get("dateModified")
                    if not versions[f"{rel} JSON-LD softwareVersion"] or not dates[f"{rel} JSON-LD dateModified"]:
                        errors.append(f"{rel} JSON-LD missing softwareVersion or dateModified")
                    if rel in comparison_pages and "fileSize" in app_node:
                        errors.append(f"{rel} JSON-LD must omit fileSize for the rolling download")
                    dl_url = app_node.get("downloadUrl") or ""
                    m_dl = re.match(r"^https://github\.com/pedronalis/rpv/releases/tag/v([0-9.]+)$", dl_url)
                    if not m_dl:
                        errors.append(f"{rel} JSON-LD unexpected downloadUrl: {dl_url!r}")
                    else:
                        versions[f"{rel} JSON-LD downloadUrl"] = m_dl.group(1)
            except json.JSONDecodeError as exc:
                errors.append(f"{rel} invalid JSON-LD: {exc}")

    non_null_versions = {k: v for k, v in versions.items() if v is not None}
    if len(set(non_null_versions.values())) > 1:
        errors.append(f"version mismatch across metadata files: {non_null_versions}")

    non_null_dates = {k: v for k, v in dates.items() if v is not None}
    if len(set(non_null_dates.values())) > 1:
        errors.append(f"release date mismatch across metadata files: {non_null_dates}")

    version = versions["PKGBUILD"]
    if version is not None:
        for path in public_pages(root):
            text = path.read_text(encoding="utf-8")
            if pin_release_links(text, version) != text:
                errors.append(f"{path.relative_to(root)}: public release links must target v{version}")
            if path.parent.name in {"guide", "guia", "vs"} and any(
                re.search(r"\b(?:MiB|MB)\b", label) for label in DOWNLOAD_LABEL_RE.findall(text)
            ):
                errors.append(f"{path.relative_to(root)}: rolling download buttons must omit package sizes")

    # 2. AUR PKGBUILD <-> .SRCINFO exact alignment
    pkgrel_pb = req_match(r"(?m)^pkgrel=([0-9]+)$", pkgbuild, "PKGBUILD pkgrel", errors)
    pkgrel_si = req_match(r"(?m)^\tpkgrel = ([0-9]+)$", srcinfo, ".SRCINFO pkgrel", errors)
    if pkgrel_pb != pkgrel_si:
        errors.append(f"AUR pkgrel mismatch: PKGBUILD={pkgrel_pb} vs .SRCINFO={pkgrel_si}")
    pb_sums = re.findall(r"'([0-9a-fA-F]{64})'", pkgbuild)
    si_sums = re.findall(r"(?m)^\tsha256sums = ([0-9a-fA-F]{64})$", srcinfo)
    if not pb_sums or pb_sums != si_sums:
        errors.append(f"AUR sha256sums mismatch: PKGBUILD={pb_sums} vs .SRCINFO={si_sums}")

    # 3. Publisher, ProductCode & Inno update hygiene
    iss_pub = req_match(r"(?m)^AppPublisher=(.+)$", rpv_iss, "rpv.iss AppPublisher", errors)
    if iss_pub != PUBLISHER:
        errors.append(f"rpv.iss AppPublisher {iss_pub!r} != {PUBLISHER!r}")
    if f"AppId={{{PRODUCT_GUID}" not in rpv_iss:
        errors.append(f"rpv.iss AppId does not match {PRODUCT_GUID}")
    if "Check: not IsRpvUpdate" not in rpv_iss:
        errors.append("rpv.iss desktop icon missing `Check: not IsRpvUpdate`")
    if "[InstallDelete]" not in rpv_iss or "rpv-restore2x-anime-v1.rpvnn" not in rpv_iss:
        errors.append("rpv.iss missing [InstallDelete] cleanup for retired rpv-restore2x-anime-v1.rpvnn")

    loc_pub = req_match(r"(?m)^Publisher:\s*(.+)$", wg_loc, "winget locale Publisher", errors)
    if loc_pub != PUBLISHER:
        errors.append(f"winget locale Publisher {loc_pub!r} != {PUBLISHER!r}")
    if f"ProductCode: '{PRODUCT_CODE}'" not in wg_inst:
        errors.append(f"winget installer missing ProductCode '{PRODUCT_CODE}'")
    if "AppsAndFeaturesEntries:" not in wg_inst or f"Publisher: {PUBLISHER}" not in wg_inst:
        errors.append("winget installer missing AppsAndFeaturesEntries aligned with AppPublisher")

    # 4. packaging/rpv.conf defaults hygiene
    if "\r" in rpv_conf_raw:
        errors.append("packaging/rpv.conf must use LF line endings in git")
    conf_map: dict[str, str] = {}
    for raw in rpv_conf_raw.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=" not in line:
            errors.append(f"packaging/rpv.conf malformed line: {raw!r}")
            continue
        k, v = line.split("=", 1)
        conf_map[k.strip()] = v.strip()
    required_conf = {
        "image-quality": "yes",
        "image-denoise": "no",
        "image-grain": "yes",
        "image-grain-guard": "yes",
        "image-neural": "auto",
        "interp": "camera",
        "pacing": "nearest",
        "cadence-dedup": "off",
        "auto-update": "yes",
    }
    for key, want in required_conf.items():
        if conf_map.get(key) != want:
            errors.append(f"packaging/rpv.conf {key}={conf_map.get(key)!r} (expected {want!r})")
    for key in ("interp", "pacing", "cadence-dedup"):
        if f"{key}={required_conf[key]}" not in pkgbuild.splitlines():
            errors.append(f"AUR fallback must set {key}={required_conf[key]}")
    if r'Source: "{#Stage}\rpv.conf"; DestDir: "{app}\share\rpv"; Flags: ignoreversion' not in rpv_iss:
        errors.append("Windows Setup must install the same base config as the portable ZIP")

    # 5. Playable extensions alignment across rpv.iss, Winget, and controls.rs::PLAYABLE
    iss_exts = set(re.findall(r'Ext\("\.([a-z0-9]+)"\)', rpv_iss))
    wg_exts_block = re.search(r"(?ms)^FileExtensions:\n((?:  - [a-z0-9]+\n)+)", wg_inst)
    wg_exts = set(re.findall(r"  - ([a-z0-9]+)", wg_exts_block.group(1))) if wg_exts_block else set()
    playable_block = re.search(r"(?ms)const PLAYABLE:\s*&\[&str\]\s*=\s*&\[(.*?)\];", controls_rs)
    playable_exts = set(re.findall(r'"([a-z0-9]+)"', playable_block.group(1))) if playable_block else set()
    if iss_exts != wg_exts:
        errors.append(
            f"extension mismatch rpv.iss vs winget: only_iss={sorted(iss_exts - wg_exts)} only_winget={sorted(wg_exts - iss_exts)}"
        )
    missing_playable = sorted(iss_exts - playable_exts)
    if missing_playable:
        errors.append(f"controls.rs::PLAYABLE missing installer extensions: {missing_playable}")

    missing_installer = sorted(playable_exts - iss_exts)
    if missing_installer:
        errors.append(f"Windows installer missing playable extensions: {missing_installer}")

    # 6. Pinned Ed25519 signing public key sanity (non-zero 32 bytes, synced across docs when present)
    m_pk = re.search(
        r"pub const RELEASE_SIGNING_PUBKEY:\s*\[u8;\s*32\]\s*=\s*\[([^\]]+)\];", update_rs, re.S
    )
    if not m_pk:
        errors.append("crates/rpv/src/update.rs missing RELEASE_SIGNING_PUBKEY")
    else:
        pk_bytes = bytes(int(tok, 16) for tok in re.findall(r"0x[0-9a-fA-F]{2}", m_pk.group(1)))
        if len(pk_bytes) != 32 or pk_bytes == bytes(32):
            errors.append("RELEASE_SIGNING_PUBKEY must be 32 non-zero bytes")
        else:
            import base64

            pk_hex = pk_bytes.hex()
            spki_b64 = base64.b64encode(
                bytes.fromhex("302a300506032b6570032100") + pk_bytes
            ).decode("ascii")
            if pk_hex not in update_rs:
                errors.append("RELEASE_SIGNING_PUBKEY doc comment hex does not match byte array")
            for doc in ["README.md", "README.pt-BR.md", "README.zh-CN.md", "README.ja.md", *SITE_PAGES]:
                doc_text = (root / doc).read_text(encoding="utf-8")
                if "BEGIN PUBLIC KEY" in doc_text and spki_b64 not in doc_text:
                    errors.append(f"{doc} Ed25519 PEM public key does not match RELEASE_SIGNING_PUBKEY")

    # 7. Desktop file sanity & no hardcoded /home/<user>/ paths in packaging/site/release scripts
    if "Exec=rpv %f" not in desktop_raw:
        errors.append("packaging/linux/rpv.desktop missing Exec=rpv %f")
    if "X-AppImage-Version=" in desktop_raw:
        errors.append("packaging/linux/rpv.desktop must not hardcode X-AppImage-Version")

    scan_files = [
        "packaging/rpv.conf",
        "packaging/linux/AppRun",
        "packaging/linux/rpv.desktop",
        "packaging/linux/rpv.appdata.xml",
        "packaging/linux/build-appimage.sh",
        "packaging/linux/aur/PKGBUILD",
        "packaging/linux/aur/.SRCINFO",
        "packaging/windows/rpv.iss",
        "packaging/windows/build.sh",
        "packaging/windows/sealed-wine.sh",
        "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.yaml",
        "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.locale.en-US.yaml",
        "packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.installer.yaml",
        "scripts/build-windows-zip.sh",
        "scripts/smoke-appimage.py",
        "scripts/release-checksums.sh",
        "scripts/release-bump.py",
        *SITE_PAGES,
        "site/sitemap.xml",
    ]
    for rel in scan_files:
        p = root / rel
        if not p.is_file():
            errors.append(f"expected release file missing: {rel}")
            continue
        content = p.read_text(encoding="utf-8")
        if HOME_PATH_RE.search(content):
            errors.append(f"hardcoded /home/<user>/ path found in {rel}")
        if "http://github.com" in content or "http://pedronalis.github.io" in content:
            errors.append(f"insecure http:// project URL in {rel}")

    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description="Verify RPV release metadata consistency")
    parser.add_argument("--root", type=Path, default=repo_root(), help="Repository root override")
    args = parser.parse_args()

    errors = check_all(args.root.resolve())
    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1
    print("ok: all release metadata, publisher, extension, rpv.conf, and signing key checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
