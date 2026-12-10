#!/usr/bin/env python3
"""Generate deterministic, disposable scan benchmark trees."""

import argparse
import hashlib
import shutil
from pathlib import Path


def file_path(root: Path, index: int) -> Path:
    return root / f"d{index // 10_000:04d}" / f"d{index // 100:04d}" / f"f{index:09d}.bin"


def generate(
    root: Path, count: int, duplicate_ratio: float, seed: int, size_variants: int
) -> tuple[int, int]:
    if count < 0:
        raise ValueError("file count must not be negative")
    if not 0 <= duplicate_ratio < 1:
        raise ValueError("duplicate ratio must be at least 0 and less than 1")
    if size_variants < 1:
        raise ValueError("size variants must be at least 1")
    if root.exists() and any(root.iterdir()):
        raise ValueError(f"output directory is not empty: {root}")

    duplicate_count = round(count * duplicate_ratio)
    unique_count = count - duplicate_count
    if count and not unique_count:
        raise ValueError("the requested ratio leaves no unique source files")
    root.mkdir(parents=True, exist_ok=True)

    for index in range(unique_count):
        path = file_path(root, index)
        path.parent.mkdir(parents=True, exist_ok=True)
        digest = hashlib.blake2b(f"{seed}:{index}".encode(), digest_size=64).digest()
        size = 64 + (index % size_variants) * 32
        payload = (digest * ((size + len(digest) - 1) // len(digest)))[:size]
        path.write_bytes(payload)

    for duplicate_index in range(duplicate_count):
        source_index = duplicate_index % unique_count
        path = file_path(root, unique_count + duplicate_index)
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(file_path(root, source_index), path)

    return unique_count, duplicate_count


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="empty or new output directory")
    parser.add_argument("--files", type=int, default=100_000, help="total files to create")
    parser.add_argument(
        "--duplicate-ratio",
        type=float,
        default=0.1,
        help="fraction of files copied from known unique files (0 <= ratio < 1)",
    )
    parser.add_argument("--seed", type=int, default=1, help="deterministic content seed")
    parser.add_argument(
        "--size-variants",
        type=int,
        default=1,
        help="number of deterministic unique-file sizes (1 is a same-size stress test)",
    )
    args = parser.parse_args()

    unique_count, duplicate_count = generate(
        args.directory, args.files, args.duplicate_ratio, args.seed, args.size_variants
    )
    print(
        f"Created {unique_count + duplicate_count} files "
        f"({unique_count} unique, {duplicate_count} duplicates) at {args.directory}"
    )


if __name__ == "__main__":
    main()
