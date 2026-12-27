#!/usr/bin/env python3
"""Pack or unpack the Windows setup's appended PE overlay payload.

Must match apps/setup/src/archive.rs:
  [ unsigned PE stub (0..image_end) ]
  [ zstd-compressed RDRPACK1 stream (payload_len bytes) ]
  [ 0..7 zero bytes aligning the trailer end to 8 bytes ]
  [ 32-byte trailer: payload_offset u64, payload_len u64, uncompressed_len u64, "RDRTAIL1" ]
  [ optional 0..7 zero bytes + WIN_CERTIFICATE appended by Authenticode signing ]

Uses only the Python standard library and the system zstd CLI. Never executes any input file.
"""

import argparse
import os
import pathlib
import shutil
import struct
import subprocess
import sys
import tempfile

MAGIC = b"RDRPACK1"
TRAILER_MAGIC = b"RDRTAIL1"
TRAILER_FMT = "<QQQ8s"
TRAILER_LEN = struct.calcsize(TRAILER_FMT)
MAX_NAME_LEN = 4096
MAX_UNCOMPRESSED = 1 << 30  # 1 GiB decompression-bomb cap
MAX_HEADER_OVERHEAD = 1 << 20  # 1 MiB for RDRPACK1 framing
IMAGE_DIRECTORY_ENTRY_SECURITY = 4
CHUNK = 1 << 20


def die(msg: str) -> "None":
    raise SystemExit(f"setup-payload: {msg}")


def find_zstd() -> str:
    # Search only absolute PATH entries so a file in the current directory is never picked.
    abs_path = os.pathsep.join(
        p for p in os.environ.get("PATH", "").split(os.pathsep) if p and os.path.isabs(p)
    )
    exe = shutil.which("zstd", path=abs_path)
    # On Windows, shutil.which can still prepend "." and return a relative path; reject it.
    if not exe or not os.path.isabs(exe):
        die("zstd CLI not found on an absolute PATH entry")
    return exe


def validate_relpath(name: str) -> list[str]:
    if not name or "\\" in name or ":" in name or "\x00" in name:
        die(f"invalid archive path: {name!r}")
    parts = name.split("/")
    if any(p in ("", ".", "..") for p in parts):
        die(f"invalid archive path: {name!r}")
    return parts


def pe_bounds(data: bytes) -> tuple[int, int, bool]:
    """Return (image_end, signed_end, has_cert) for a PE32 or PE32+ image."""
    file_len = len(data)
    if file_len < 64 or data[:2] != b"MZ":
        die("not a PE file (missing MZ header)")
    (pe,) = struct.unpack_from("<I", data, 0x3C)
    opt = pe + 24
    if opt > file_len or data[pe : pe + 4] != b"PE\x00\x00":
        die("not a PE file (missing PE signature)")
    (num_sections,) = struct.unpack_from("<H", data, pe + 6)
    (opt_size,) = struct.unpack_from("<H", data, pe + 20)
    if opt_size < 2 or opt + opt_size > file_len:
        die("truncated PE optional header")
    (magic,) = struct.unpack_from("<H", data, opt)
    if magic == 0x010B:  # PE32
        rva_count_off, dirs_off = 92, 96
    elif magic == 0x020B:  # PE32+ (x64, arm64)
        rva_count_off, dirs_off = 108, 112
    else:
        die(f"unsupported PE optional header magic: 0x{magic:04x}")
    if opt_size < dirs_off:
        die("truncated PE optional header fields")
    (size_of_headers,) = struct.unpack_from("<I", data, opt + 60)
    (num_dirs,) = struct.unpack_from("<I", data, opt + rva_count_off)

    sections = opt + opt_size
    sections_end = sections + num_sections * 40
    if sections_end > file_len:
        die("truncated PE section table")
    image_end = max(size_of_headers, sections_end)
    for i in range(num_sections):
        raw_size, raw_ptr = struct.unpack_from("<II", data, sections + i * 40 + 16)
        if raw_size > 0:
            if raw_ptr + raw_size > file_len:
                die("PE section extends past EOF")
            image_end = max(image_end, raw_ptr + raw_size)
    if image_end > file_len:
        die("PE headers extend past EOF")

    cert_off = cert_size = 0
    if num_dirs > IMAGE_DIRECTORY_ENTRY_SECURITY:
        dir_off = dirs_off + IMAGE_DIRECTORY_ENTRY_SECURITY * 8
        if opt_size < dir_off + 8:
            die("truncated PE security data directory")
        cert_off, cert_size = struct.unpack_from("<II", data, opt + dir_off)

    if cert_off == 0 and cert_size == 0:
        return image_end, file_len, False
    if cert_off == 0 or cert_size == 0:
        die("malformed PE security data directory")
    if cert_off < image_end or cert_off + cert_size != file_len:
        die("PE certificate table does not sit cleanly at EOF after image sections")
    return image_end, cert_off, True


def find_overlay(data: bytes) -> tuple[int, int, int, bool]:
    """Return (payload_offset, payload_len, uncompressed_len, has_cert)."""
    image_end, signed_end, has_cert = pe_bounds(data)
    end = signed_end
    if has_cert:
        stripped = 0
        while stripped < 7 and end > image_end and data[end - 1] == 0:
            end -= 1
            stripped += 1
    if end == image_end:
        die("setup executable has no appended payload")
    if end - image_end < TRAILER_LEN:
        die("truncated setup payload trailer")
    trailer_start = end - TRAILER_LEN
    offset, length, uncompressed_len, magic = struct.unpack_from(TRAILER_FMT, data, trailer_start)
    if magic != TRAILER_MAGIC:
        die("missing or corrupt setup payload trailer magic")
    payload_end = offset + length
    if offset != image_end or length == 0 or payload_end > trailer_start or trailer_start - payload_end >= 8:
        die("invalid setup payload trailer bounds")
    if any(b != 0 for b in data[payload_end:trailer_start]):
        die("non-zero alignment padding before setup payload trailer")
    return offset, length, uncompressed_len, has_cert


def collect_files(root: pathlib.Path) -> list[tuple[str, pathlib.Path]]:
    if not root.is_dir() or root.is_symlink():
        die(f"payload directory does not exist or is a symlink: {root}")
    found: list[tuple[str, pathlib.Path]] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        cur = pathlib.Path(dirpath)
        for d in dirnames:
            dp = cur / d
            if dp.is_symlink():
                die(f"refusing symlink directory in payload: {dp}")
        for fn in filenames:
            fp = cur / fn
            if fp.is_symlink() or not fp.is_file():
                die(f"refusing non-regular file in payload: {fp}")
            rel = fp.relative_to(root).as_posix()
            validate_relpath(rel)
            found.append((rel, fp))
    found.sort(key=lambda item: item[0])
    if not found:
        die(f"payload directory is empty: {root}")
    return found


def cmd_pack(args: argparse.Namespace) -> None:
    zstd = find_zstd()
    stub = pathlib.Path(args.stub).read_bytes()
    image_end, _, has_cert = pe_bounds(stub)
    if has_cert:
        die("setup stub must be unsigned before packing")
    if len(stub) != image_end:
        die("setup stub already has trailing overlay bytes")

    files = collect_files(pathlib.Path(args.payload_dir))
    with tempfile.TemporaryDirectory(prefix="setup-payload-") as tmp:
        raw_path = pathlib.Path(tmp) / "payload.raw"
        zst_path = pathlib.Path(tmp) / "payload.zst"
        total = 0
        with raw_path.open("wb") as raw:
            raw.write(MAGIC)
            for rel, fp in files:
                name_bytes = rel.encode("utf-8")
                if len(name_bytes) > MAX_NAME_LEN:
                    die(f"archive path too long: {rel}")
                size = fp.stat().st_size
                total += size
                if total > MAX_UNCOMPRESSED:
                    die(f"payload exceeds {MAX_UNCOMPRESSED} bytes")
                raw.write(struct.pack("<I", len(name_bytes)))
                raw.write(name_bytes)
                raw.write(struct.pack("<Q", size))
                written = 0
                with fp.open("rb") as src:
                    while chunk := src.read(CHUNK):
                        raw.write(chunk)
                        written += len(chunk)
                if written != size:
                    die(f"file changed size while packing: {fp}")
            raw.write(struct.pack("<I", 0))

        # 64 MiB window (--long=26) matches archive.rs's 128 MiB decoder limit (window_log_max 27).
        subprocess.run(
            [zstd, "-19", "--long=26", "-T0", "-q", "-f", "-o", str(zst_path), "--", str(raw_path)],
            check=True,
        )
        packed = zst_path.read_bytes()

    if not packed:
        die("compressed payload is empty")
    # Pad before the 32-byte trailer so the whole unsigned setup is already 8-byte aligned for
    # Authenticode's WIN_CERTIFICATE block.
    pad = (-(len(stub) + len(packed))) % 8
    total_len = len(stub) + len(packed) + pad + TRAILER_LEN
    if total_len >= (1 << 32):
        die("packed setup exceeds 4 GiB PE limit")
    trailer = struct.pack(TRAILER_FMT, len(stub), len(packed), total, TRAILER_MAGIC)

    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("wb") as dst:
        dst.write(stub)
        dst.write(packed)
        if pad:
            dst.write(b"\x00" * pad)
        dst.write(trailer)


def read_exact(stream, n: int, budget: list[int]) -> bytes:
    if n > budget[0]:
        die("decompressed stream exceeded size limit")
    budget[0] -= n
    buf = bytearray()
    while len(buf) < n:
        chunk = stream.read(n - len(buf))
        if not chunk:
            die("unexpected EOF in decompressed payload")
        buf.extend(chunk)
    return bytes(buf)


def cmd_unpack(args: argparse.Namespace) -> None:
    zstd = find_zstd()
    data = pathlib.Path(args.setup).read_bytes()
    offset, length, uncompressed_len, has_cert = find_overlay(data)
    if args.require_unsigned and has_cert:
        die("expected an unsigned setup executable")
    if args.require_signed and not has_cert:
        die("expected a signed setup executable (missing PE certificate table)")
    if uncompressed_len > MAX_UNCOMPRESSED:
        die(f"declared uncompressed size {uncompressed_len} exceeds {MAX_UNCOMPRESSED}")

    out_dir = pathlib.Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    if any(out_dir.iterdir()):
        die(f"output directory is not empty: {out_dir}")
    out_root = out_dir.resolve()

    if args.stub:
        stub_path = pathlib.Path(args.stub)
        stub_path.parent.mkdir(parents=True, exist_ok=True)
        stub_path.write_bytes(data[:offset])

    seen: list[str] = []
    seen_lower: set[str] = set()
    total = 0
    budget = [uncompressed_len + MAX_HEADER_OVERHEAD]
    with tempfile.TemporaryDirectory(prefix="setup-payload-") as tmp:
        zst_path = pathlib.Path(tmp) / "payload.zst"
        zst_path.write_bytes(data[offset : offset + length])
        proc = subprocess.Popen(
            [zstd, "-d", "--long=27", "-q", "-c", "--", str(zst_path)],
            stdout=subprocess.PIPE,
        )
        assert proc.stdout is not None
        try:
            if read_exact(proc.stdout, len(MAGIC), budget) != MAGIC:
                die("invalid RDRPACK1 magic")
            while True:
                (name_len,) = struct.unpack("<I", read_exact(proc.stdout, 4, budget))
                if name_len == 0:
                    break
                if name_len > MAX_NAME_LEN:
                    die("archive path length exceeds limit")
                try:
                    name = read_exact(proc.stdout, name_len, budget).decode("utf-8")
                except UnicodeDecodeError:
                    die("archive path is not valid UTF-8")
                parts = validate_relpath(name)
                if args.expect is not None and name not in args.expect:
                    die(f"unexpected payload file: {name!r}")
                key = name.lower()
                if key in seen_lower:
                    die(f"duplicate archive path (case-insensitive): {name!r}")
                seen_lower.add(key)
                seen.append(name)

                dest = out_dir.joinpath(*parts)
                if not dest.resolve().is_relative_to(out_root):
                    die(f"archive path escapes output directory: {name!r}")

                (size,) = struct.unpack("<Q", read_exact(proc.stdout, 8, budget))
                if total + size > uncompressed_len:
                    die("payload bytes exceed trailer uncompressed_len")
                dest.parent.mkdir(parents=True, exist_ok=True)
                left = size
                with dest.open("wb") as dst:
                    while left > 0:
                        chunk = read_exact(proc.stdout, min(left, CHUNK), budget)
                        dst.write(chunk)
                        left -= len(chunk)
                total += size

            if proc.stdout.read(1):
                die("trailing bytes after end of RDRPACK1 archive")
        except BaseException:
            proc.kill()
            proc.wait()
            raise
        finally:
            proc.stdout.close()
        rc = proc.wait()
        if rc != 0:
            die(f"zstd exited with status {rc}")

    if total != uncompressed_len:
        die(f"unpacked {total} bytes, expected {uncompressed_len}")
    if args.expect is not None and sorted(seen) != sorted(args.expect):
        die(f"unexpected payload files: got {sorted(seen)}, expected {sorted(args.expect)}")


def main(argv: list[str]) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_pack = sub.add_parser("pack", help="append a compressed payload directory to an unsigned stub")
    p_pack.add_argument("stub")
    p_pack.add_argument("payload_dir")
    p_pack.add_argument("out")
    p_pack.set_defaults(func=cmd_pack)

    p_unpack = sub.add_parser("unpack", help="extract the payload directory from a setup executable")
    p_unpack.add_argument("setup")
    p_unpack.add_argument("out_dir")
    p_unpack.add_argument("--stub", help="also write the PE stub bytes (0..payload_offset) here")
    p_unpack.add_argument("--expect", action="append", help="exact expected relative path (repeatable)")
    sig = p_unpack.add_mutually_exclusive_group()
    sig.add_argument("--require-unsigned", action="store_true")
    sig.add_argument("--require-signed", action="store_true")
    p_unpack.set_defaults(func=cmd_unpack)

    args = parser.parse_args(argv)
    args.func(args)


if __name__ == "__main__":
    main(sys.argv[1:])
