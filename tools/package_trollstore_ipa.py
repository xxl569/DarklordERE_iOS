#!/usr/bin/env python3
"""Darklord ERE iOS (TrollStore) PCK 导出、3 秒热打包与合规硬检工具。"""

from __future__ import annotations

import argparse
import json
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

REQUIRED_ENTITLEMENTS = [
    "get-task-allow",
    "com.apple.developer.kernel.increased-memory-limit",
    "com.apple.developer.kernel.extended-virtual-addressing",
]

FORBIDDEN_EXTS = {
    ".lst",
    ".ogg",
    ".wav",
    ".ttf",
    ".otf",
    ".dll",
    ".exe",
    ".bat",
    ".rs",
    ".pfs",
    ".arc",
    ".ogv",
    ".dat",
}

FORBIDDEN_NAMES = {"lcsebody1", "soundpacksevo", "uif_config.json", "wenquanyi_cnjp.ttf"}


def run_cmd(cmd: list[str], cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"命令执行失败 ({proc.returncode}): {' '.join(cmd)}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc


def cmd_export_pck(args: argparse.Namespace) -> None:
    godot = Path(args.godot).resolve()
    project_dir = Path(args.project).resolve()
    output = Path(args.output).resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    run_cmd([str(godot), "--headless", "--path", str(project_dir), "--export-pack", "iOS", str(output)])
    size_mb = output.stat().st_size / (1024 * 1024)
    print(f"[export-pck] 导出完成: {output} ({size_mb:.2f} MiB)")


def _add_dir_to_zip(zf: zipfile.ZipFile, src_dir: Path, arc_root: str, exec_name: str | None) -> None:
    for root, dirs, files in os.walk(src_dir):
        dirs.sort()
        files.sort()
        rel_root = Path(root).relative_to(src_dir)
        for fname in files:
            fpath = Path(root) / fname
            arcname = str(Path(arc_root) / rel_root / fname).replace("\\", "/")
            info = zipfile.ZipInfo(arcname)
            info.compress_type = zipfile.ZIP_DEFLATED
            is_exec = (exec_name is not None and fname == exec_name and str(rel_root) == ".")
            mode = 0o100755 if is_exec else 0o100644
            info.external_attr = mode << 16
            with open(fpath, "rb") as f:
                zf.writestr(info, f.read())


def cmd_package(args: argparse.Namespace) -> None:
    shell_path = Path(args.app_shell).resolve()
    pck_path = Path(args.pck).resolve() if args.pck else None
    out_ipa = Path(args.output).resolve()
    out_ipa.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="darklord_ipa_") as tmp:
        tmp_dir = Path(tmp)
        app_dir: Path | None = None
        if shell_path.is_dir() and shell_path.suffix == ".app":
            app_dir = tmp_dir / shell_path.name
            shutil.copytree(shell_path, app_dir, symlinks=True)
        else:
            with zipfile.ZipFile(shell_path, "r") as zf:
                zf.extractall(tmp_dir)
            for candidate in tmp_dir.rglob("*.app"):
                if candidate.is_dir():
                    app_dir = candidate
                    break
        if app_dir is None:
            raise RuntimeError(f"未在母包中找到 .app 目录: {shell_path}")

        info_plist = app_dir / "Info.plist"
        with open(info_plist, "rb") as f:
            plist_data = plistlib.load(f)
        exec_name = str(plist_data.get("CFBundleExecutable", app_dir.stem))

        if pck_path is not None:
            if not pck_path.is_file():
                raise RuntimeError(f"PCK 文件不存在: {pck_path}")
            # 替换 .app 内全部 .pck（保持 Godot 主包名一致）
            existing_pcks = list(app_dir.glob("*.pck"))
            if existing_pcks:
                for ep in existing_pcks:
                    shutil.copy2(pck_path, ep)
            else:
                shutil.copy2(pck_path, app_dir / f"{exec_name}.pck")

        # 若同时指定了 --out-shell，输出纯净热打包母包 Shell.zip
        if args.out_shell:
            out_shell = Path(args.out_shell).resolve()
            out_shell.parent.mkdir(parents=True, exist_ok=True)
            with zipfile.ZipFile(out_shell, "w", compression=zipfile.ZIP_DEFLATED) as zf:
                _add_dir_to_zip(zf, app_dir, app_dir.name, exec_name)
            print(f"[package] 已输出母包: {out_shell} ({out_shell.stat().st_size / (1024*1024):.2f} MiB)")

        with zipfile.ZipFile(out_ipa, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            _add_dir_to_zip(zf, app_dir, f"Payload/{app_dir.name}", exec_name)
        print(f"[package] 已输出 IPA: {out_ipa} ({out_ipa.stat().st_size / (1024*1024):.2f} MiB)")


def _check_macho_arm64(bin_bytes: bytes) -> bool:
    if len(bin_bytes) < 16:
        return False
    magic = struct.unpack_from("<I", bin_bytes, 0)[0]
    # MH_MAGIC_64 = 0xfeedfacf, CPU_TYPE_ARM64 = 0x0100000c
    if magic == 0xFEEDFACF:
        cputype = struct.unpack_from("<I", bin_bytes, 4)[0]
        return cputype == 0x0100000C
    # FAT_MAGIC = 0xcafebabe (big-endian)
    magic_be = struct.unpack_from(">I", bin_bytes, 0)[0]
    if magic_be == 0xCAFEBABE:
        nfat = struct.unpack_from(">I", bin_bytes, 4)[0]
        for i in range(nfat):
            cputype = struct.unpack_from(">I", bin_bytes, 8 + i * 20)[0]
            if cputype == 0x0100000C:
                return True
    return False


def cmd_verify_ipa(args: argparse.Namespace) -> None:
    ipa_path = Path(args.ipa).resolve()
    if not ipa_path.is_file():
        raise RuntimeError(f"IPA 不存在: {ipa_path}")

    errors: list[str] = []
    report: dict[str, object] = {
        "ipa": str(ipa_path),
        "size_mb": round(ipa_path.stat().st_size / (1024 * 1024), 2),
    }

    with zipfile.ZipFile(ipa_path, "r") as zf:
        infos = zf.infolist()
        names = [i.filename for i in infos]
        app_prefixes = sorted({n.split("/")[1] for n in names if n.startswith("Payload/") and len(n.split("/")) >= 3 and n.split("/")[1].endswith(".app")})
        if len(app_prefixes) != 1:
            errors.append(f"Payload/*.app 数量异常: {app_prefixes}")
        app_name = app_prefixes[0] if app_prefixes else ""
        plist_member = f"Payload/{app_name}/Info.plist"
        if plist_member not in names:
            errors.append(f"缺少 {plist_member}")
            plist_data = {}
        else:
            plist_data = plistlib.loads(zf.read(plist_member))

        exec_name = str(plist_data.get("CFBundleExecutable", ""))
        exec_member = f"Payload/{app_name}/{exec_name}"
        report["bundle_id"] = plist_data.get("CFBundleIdentifier")
        report["min_ios_version"] = plist_data.get("MinimumOSVersion")
        report["file_sharing"] = bool(plist_data.get("UIFileSharingEnabled"))
        report["open_in_place"] = bool(plist_data.get("LSSupportsOpeningDocumentsInPlace"))
        report["requires_full_screen"] = bool(plist_data.get("UIRequiresFullScreen"))

        if not report["file_sharing"] or not report["open_in_place"]:
            errors.append("Info.plist 缺少 UIFileSharingEnabled 或 LSSupportsOpeningDocumentsInPlace")
        if not report["requires_full_screen"]:
            errors.append("Info.plist 缺少 UIRequiresFullScreen=true")

        # 校验主可执行文件权限 0755、arm64 Mach-O 与嵌入 Entitlements
        exec_info = next((i for i in infos if i.filename == exec_member), None)
        if exec_info is None:
            errors.append(f"缺少主可执行文件: {exec_member}")
        else:
            perm = (exec_info.external_attr >> 16) & 0o777
            report["exec_perm"] = oct(perm)
            if (perm & 0o111) == 0:
                errors.append(f"主可执行文件缺少执行权限: {oct(perm)}")
            bin_bytes = zf.read(exec_member)
            is_arm64 = _check_macho_arm64(bin_bytes)
            report["macho_arm64"] = is_arm64
            if not is_arm64:
                errors.append("主可执行文件不是 arm64 Mach-O")
            missing_ent = [k for k in REQUIRED_ENTITLEMENTS if k.encode("utf-8") not in bin_bytes]
            report["missing_entitlements"] = missing_ent
            if missing_ent:
                errors.append(f"主二进制缺少 TrollStore Entitlements: {missing_ent}")

        # 校验 .pck 存在与零外置资产/TTF 泄漏
        pck_members = [n for n in names if n.startswith(f"Payload/{app_name}/") and n.endswith(".pck")]
        report["pck_files"] = pck_members
        if not pck_members:
            errors.append("IPA 内缺少 .pck 数据包")

        leaked: list[str] = []
        for n in names:
            base = os.path.basename(n).lower()
            ext = os.path.splitext(base)[1]
            if base in FORBIDDEN_NAMES or ext in FORBIDDEN_EXTS:
                leaked.append(n)
        report["leaked_files"] = leaked
        if leaked:
            errors.append(f"IPA 内检测到禁止入壳的外置资产或字体: {leaked[:10]}")

    report["passed"] = len(errors) == 0
    report["errors"] = errors

    if args.report:
        rp = Path(args.report).resolve()
        rp.parent.mkdir(parents=True, exist_ok=True)
        rp.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")

    print(json.dumps(report, ensure_ascii=False, indent=2))
    if errors:
        sys.exit(1)


def main() -> None:
    parser = argparse.ArgumentParser(description="Darklord ERE TrollStore IPA 工具")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_exp = sub.add_parser("export-pck")
    p_exp.add_argument("--godot", required=True)
    p_exp.add_argument("--project", default="project")
    p_exp.add_argument("--output", required=True)
    p_exp.set_defaults(func=cmd_export_pck)

    p_pkg = sub.add_parser("package")
    p_pkg.add_argument("--app-shell", required=True)
    p_pkg.add_argument("--pck", default=None)
    p_pkg.add_argument("--out-shell", default=None)
    p_pkg.add_argument("--output", required=True)
    p_pkg.set_defaults(func=cmd_package)

    p_ver = sub.add_parser("verify-ipa")
    p_ver.add_argument("--ipa", required=True)
    p_ver.add_argument("--report", default="reports/ipa_report.json")
    p_ver.set_defaults(func=cmd_verify_ipa)

    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
