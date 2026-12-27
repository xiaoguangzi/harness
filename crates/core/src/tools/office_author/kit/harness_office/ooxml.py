"""OOXML unpack, pack, and structural integrity validation."""

from __future__ import annotations

import os
import posixpath
import shutil
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any, Dict, List
from xml.dom import minidom
from zipfile import ZIP_DEFLATED, BadZipFile, ZipFile


XML_SUFFIXES = (".xml", ".rels")


def unpack(src_path: str | Path, out_dir: str | Path) -> Dict[str, Any]:
    src = Path(src_path)
    dst = Path(out_dir)
    if not src.is_file():
        raise FileNotFoundError(f"Source file not found: {src}")
    if dst.exists():
        shutil.rmtree(dst)
    dst.mkdir(parents=True, exist_ok=True)
    file_count = 0
    with ZipFile(src, "r") as zf:
        for info in zf.infolist():
            if info.is_dir():
                continue
            rel = info.filename.replace("\\", "/").lstrip("/")
            if ".." in Path(rel).parts:
                raise ValueError(f"Unsafe zip member path: {info.filename}")
            target = dst / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            data = zf.read(info.filename)
            if rel.lower().endswith(XML_SUFFIXES):
                try:
                    parsed = minidom.parseString(data)
                    pretty = parsed.toprettyxml(indent="  ", encoding="utf-8")
                    lines = [ln for ln in pretty.splitlines(keepends=True) if ln.strip()]
                    data = b"".join(lines)
                except Exception:
                    pass
            target.write_bytes(data)
            file_count += 1
    return {"source": str(src), "output_dir": str(dst), "files": file_count}


def pack(src_dir: str | Path, dst_path: str | Path) -> Dict[str, Any]:
    root = Path(src_dir)
    dst = Path(dst_path)
    if not root.is_dir():
        raise FileNotFoundError(f"Unpacked directory not found: {root}")
    xml_errors: List[str] = []
    members: List[Path] = []
    for path in sorted(root.rglob("*")):
        if path.is_dir():
            continue
        rel = path.relative_to(root).as_posix()
        if rel.endswith(".DS_Store") or "/__MACOSX/" in f"/{rel}":
            continue
        if rel.lower().endswith(XML_SUFFIXES):
            try:
                ET.fromstring(path.read_bytes())
            except ET.ParseError as exc:
                xml_errors.append(f"{rel}: {exc}")
        members.append(path)
    if xml_errors:
        raise ValueError("Invalid XML before packing:\n" + "\n".join(xml_errors[:10]))
    dst.parent.mkdir(parents=True, exist_ok=True)
    tmp = dst.with_suffix(dst.suffix + ".tmp")
    with ZipFile(tmp, "w", compression=ZIP_DEFLATED) as zf:
        for path in members:
            rel = path.relative_to(root).as_posix()
            zf.write(path, arcname=rel)
    os.replace(tmp, dst)
    return {"source_dir": str(root), "output": str(dst), "files": len(members)}


def validate_package(path: str | Path) -> Dict[str, Any]:
    """Check ZIP validity, XML well-formedness, content types, and internal relationships."""
    src = Path(path)
    errors: List[str] = []
    warnings: List[str] = []
    xml_checked = 0
    if not src.is_file():
        return {"ok": False, "errors": [f"File not found: {src}"], "warnings": [], "xml_checked": 0}
    try:
        zf = ZipFile(src, "r")
    except BadZipFile as exc:
        return {"ok": False, "errors": [f"Corrupt ZIP archive: {exc}"], "warnings": [], "xml_checked": 0}

    with zf:
        bad = zf.testzip()
        if bad is not None:
            errors.append(f"CRC mismatch in ZIP member: {bad}")
        names = {info.filename.replace("\\", "/") for info in zf.infolist() if not info.is_dir()}
        if "[Content_Types].xml" not in names:
            errors.append("Missing [Content_Types].xml")
        if "_rels/.rels" not in names:
            errors.append("Missing _rels/.rels")

        for info in zf.infolist():
            if info.is_dir():
                continue
            name = info.filename.replace("\\", "/")
            if not name.lower().endswith(XML_SUFFIXES):
                continue
            try:
                root = ET.fromstring(zf.read(info.filename))
                xml_checked += 1
            except ET.ParseError as exc:
                errors.append(f"Malformed XML in {name}: {exc}")
                continue
            if name.endswith(".rels"):
                rels_parent = posixpath.dirname(posixpath.dirname(name))
                for rel in root:
                    if not rel.tag.endswith("Relationship"):
                        continue
                    if rel.attrib.get("TargetMode", "").lower() == "external":
                        continue
                    target = rel.attrib.get("Target", "")
                    if not target or target.startswith("#"):
                        continue
                    if target.startswith("/"):
                        resolved = target.lstrip("/")
                    else:
                        resolved = posixpath.normpath(posixpath.join(rels_parent, target))
                    if resolved not in names:
                        errors.append(f"Broken relationship in {name}: target '{target}' -> '{resolved}' missing")

    return {"ok": len(errors) == 0, "errors": errors, "warnings": warnings, "xml_checked": xml_checked}
