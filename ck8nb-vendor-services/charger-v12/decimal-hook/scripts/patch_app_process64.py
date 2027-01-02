#!/usr/bin/env python3
"""
Option B ROM Kitchen Integrator & Recovery Tool for liboplus_decimal_hook.so.
- Validates ELF64 AArch64 headers on app_process64 before touching anything.
- Creates an immutable SHA-256-verified backup (app_process64.orig).
- Injects DT_NEEDED: liboplus_decimal_hook.so via patchelf (zero APK/JAR edits).
- Verifies resulting NEEDED table with readelf -d.
- Supports --restore to revert byte-for-byte to original app_process64.
"""

import argparse
import hashlib
import os
import shutil
import struct
import subprocess
import sys

LIB_NAME = "liboplus_decimal_hook.so"


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_elf64(path: str, require_aarch64: bool = True) -> dict:
    with open(path, "rb") as f:
        hdr = f.read(64)
    if len(hdr) < 64 or hdr[:4] != b"\x7fELF":
        raise ValueError(f"{path} is not a valid ELF binary")
    ei_class = hdr[4]
    ei_data = hdr[5]
    e_type, e_machine = struct.unpack_from("<HH", hdr, 16)
    if ei_class != 2 or ei_data != 1:
        raise ValueError(f"{path} is not ELF64 little-endian (class={ei_class}, data={ei_data})")
    if require_aarch64 and e_machine != 183:
        raise ValueError(f"{path} is not AArch64 (e_machine={e_machine}, expected 183)")
    return {"class": ei_class, "data": ei_data, "e_type": e_type, "e_machine": e_machine}


def read_needed(path: str) -> list[str]:
    out = subprocess.check_output(["readelf", "-d", path], text=True, errors="replace")
    needed = []
    for line in out.splitlines():
        if "(NEEDED)" in line and "[" in line and "]" in line:
            needed.append(line.split("[", 1)[1].split("]", 1)[0])
    return needed


def resolve_system_root(root: str) -> str:
    # Support both unpacked /system/system/... (SAR) and flat /system/...
    if os.path.exists(os.path.join(root, "system", "bin", "app_process64")):
        return os.path.join(root, "system")
    if os.path.exists(os.path.join(root, "bin", "app_process64")):
        return root
    raise FileNotFoundError(f"Could not find bin/app_process64 under {root}")


def cmd_patch(args: argparse.Namespace) -> int:
    sys_root = resolve_system_root(args.system_dir)
    app_proc = os.path.join(sys_root, "bin", "app_process64")
    backup = app_proc + ".orig"
    backup_sha = backup + ".sha256"
    lib_dst = os.path.join(sys_root, "lib64", LIB_NAME)

    info = verify_elf64(app_proc, require_aarch64=not args.allow_host_elf)
    print(f"[OK] Verified app_process64 ELF64 (e_machine={info['e_machine']})")

    if not os.path.exists(args.hook_so):
        raise FileNotFoundError(f"Hook library not found: {args.hook_so}")
    verify_elf64(args.hook_so, require_aarch64=not args.allow_host_elf)
    print(f"[OK] Verified {args.hook_so}")

    orig_needed = read_needed(app_proc)
    print(f"[INFO] Original NEEDED ({len(orig_needed)}): {', '.join(orig_needed)}")

    if not os.path.exists(backup):
        shutil.copy2(app_proc, backup)
        digest = sha256_file(backup)
        with open(backup_sha, "w", encoding="utf-8", newline="\n") as f:
            f.write(f"{digest}  app_process64.orig\n")
        print(f"[OK] Backed up original app_process64 -> {backup} (SHA-256: {digest[:16]}...)")
    else:
        print(f"[INFO] Keeping existing immutable backup: {backup}")

    if LIB_NAME not in orig_needed:
        if shutil.which("patchelf") is None:
            raise RuntimeError("patchelf not found in PATH; install patchelf before patching")
        subprocess.check_call(["patchelf", "--add-needed", LIB_NAME, app_proc])
        print(f"[OK] Injected DT_NEEDED: {LIB_NAME}")
    else:
        print(f"[INFO] {LIB_NAME} already present in DT_NEEDED")

    new_needed = read_needed(app_proc)
    if LIB_NAME not in new_needed:
        raise RuntimeError(f"Verification failed: {LIB_NAME} missing from readelf -d")
    for dep in orig_needed:
        if dep not in new_needed:
            raise RuntimeError(f"Verification failed: original NEEDED {dep} dropped!")

    os.makedirs(os.path.dirname(lib_dst), exist_ok=True)
    shutil.copy2(args.hook_so, lib_dst)
    os.chmod(lib_dst, 0o644)
    print(f"[OK] Installed {lib_dst} (mode 0644)")
    print(f"[OK] Verified NEEDED ({len(new_needed)}): {', '.join(new_needed)}")
    print("[NOTE] Ensure file_contexts assigns u:object_r:system_lib_file:s0 to /system/lib64/liboplus_decimal_hook.so when repacking system.img.")
    return 0


def cmd_restore(args: argparse.Namespace) -> int:
    sys_root = resolve_system_root(args.system_dir)
    app_proc = os.path.join(sys_root, "bin", "app_process64")
    backup = app_proc + ".orig"
    backup_sha = backup + ".sha256"
    lib_dst = os.path.join(sys_root, "lib64", LIB_NAME)

    if not os.path.exists(backup):
        raise FileNotFoundError(f"Backup not found: {backup}")
    if os.path.exists(backup_sha):
        expected = open(backup_sha, "r", encoding="utf-8").read().strip().split()[0]
        actual = sha256_file(backup)
        if actual != expected:
            raise RuntimeError(f"Backup SHA-256 mismatch! expected={expected} actual={actual}")
        print(f"[OK] Verified backup SHA-256: {actual[:16]}...")

    shutil.copy2(backup, app_proc)
    if os.path.exists(lib_dst):
        os.remove(lib_dst)
        print(f"[OK] Removed {lib_dst}")
    print(f"[OK] Restored original {app_proc} byte-for-byte.")
    return 0


def main() -> int:
    p = argparse.ArgumentParser(description="Option B ROM app_process64 DT_NEEDED integrator")
    sub = p.add_subparsers(dest="cmd", required=True)

    sp = sub.add_parser("patch", help="Patch isolated system dir app_process64 + install hook .so")
    sp.add_argument("--system-dir", required=True, help="Path to isolated unpacked system directory")
    sp.add_argument("--hook-so", required=True, help="Path to compiled arm64 liboplus_decimal_hook.so")
    sp.add_argument("--allow-host-elf", action="store_true", help="Allow x86_64 ELF for host unit test")
    sp.set_defaults(func=cmd_patch)

    sr = sub.add_parser("restore", help="Restore original app_process64 from verified backup")
    sr.add_argument("--system-dir", required=True, help="Path to unpacked system directory")
    sr.set_defaults(func=cmd_restore)

    args = p.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
