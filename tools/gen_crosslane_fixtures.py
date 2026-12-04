#!/usr/bin/env python3
"""Append synthetic wave64 cross-lane fixtures assembled by LLVM (never corpus bytes)."""

import pathlib
import re
import subprocess

ROOT = pathlib.Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "crates/nativ64-gpu/src/shader/spirv/fixtures.txt"


def instructions():
    for half in ["lo", "hi"]:
        yield f"s_mov_b32 s0, vcc_{half}"
    yield "v_mov_b32_e32 v5, s7"
    yield "v_mov_b32_e32 v3, s4"
    yield "buffer_store_dword v3, v0, s[12:15], 0 offen"
    yield "buffer_store_dword v1, v0, s[12:15], 0 offen"
    yield "s_cbranch_execz 2"
    yield "[w64] s_bcnt1_i32_b64 s6, s[8:9]"
    yield "[w64] s_mov_b64 s[8:9], vcc"
    yield "[w64] s_bcnt1_i32_b64 s7, exec"
    yield "[w64] s_bcnt1_i32_b64 s4, exec"
    for op, identity in [
        ("v_add_nc_u32", "0"),
        ("v_min_u32", "-1"),
        ("v_max_u32", "0"),
        ("v_min_i32", "0x7fffffff"),
        ("v_max_i32", "0x80000000"),
        ("v_and_b32", "-1"),
        ("v_or_b32", "0"),
        ("v_xor_b32", "0"),
        ("v_add_f32", "0"),
        ("v_min_f32", "0x7f800000"),
        ("v_max_f32", "0xff800000"),
    ]:
        yield f"[w64] v_cndmask_b32_e64 v1, {identity}, v0, s[4:5]"
        for control in [
            "quad_perm:[1,0,3,2]", "quad_perm:[2,3,0,1]",
            "row_half_mirror", "row_mirror",
        ]:
            yield f"{op}_dpp v1, v1, v1 {control} row_mask:0xf bank_mask:0xf fi:1"
        yield f"{op}_e32 v1, v1, v2"
        yield f"{op}_e32 v1, s6, v1"


def main():
    existing = {line.split("\t", 1)[1] for line in FIXTURES.read_text().splitlines() if "\t" in line}
    additions = []
    for text in dict.fromkeys(instructions()):
        if text in existing:
            continue
        asm = text.removeprefix("[w64] ")
        result = subprocess.run(
            ["llvm-mc", "-arch=amdgcn", "-mcpu=gfx1013", "-mattr=+wavefrontsize64", "-show-encoding"],
            input=asm + "\n", text=True, capture_output=True, check=True,
        )
        match = re.search(r"encoding: \[([^]]+)\]", result.stdout)
        if not match:
            raise RuntimeError(result.stdout)
        encoded = bytes(int(byte.strip(), 16) for byte in match[1].split(","))
        additions.append(f"{encoded.hex()}\t{text}\n")
    with FIXTURES.open("a") as out:
        out.writelines(additions)
    print(f"Appended {len(additions)} synthetic LLVM fixtures")


if __name__ == "__main__":
    main()
