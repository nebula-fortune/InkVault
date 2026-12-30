#!/usr/bin/env python3
"""核对更新端点清单 updates/latest.json：每个平台的下载地址都能下到文件，
且文件的签名能用 pubkey 验过——校验步骤和 tauri-plugin-updater 里的一样
（signature / pubkey 都是 base64 包着的 minisign 文本；Ed25519 预哈希：验文件的
BLAKE2b-512，再验「签名 + 信任注释」的全局签名；签名里带 version 时还要等于清单版本）。

用法: scripts/verify_manifest.py [清单] [tauri.conf.json] [--local 平台=文件 ...]
  文件默认按清单里的 URL 下载（核对线上状态）；--local 用本地文件代替下载
  （刚打包上传完时用；仍会 HEAD 清单里的地址核对线上文件大小）。
  退出码 0 = 全部有效，1 = 有平台下载失败或校验失败。
依赖: python3 的 cryptography
"""
import base64
import hashlib
import json
import sys
import time
import urllib.request

try:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
except ImportError:  # pragma: no cover
    sys.exit("缺少 cryptography 包（pip install cryptography），无法校验签名")

PREFIX_TC = "trusted comment: "
UA = {"User-Agent": "inkvault-verify"}


def request(url, method="GET", attempts=3, timeout=120):
    """带重试的请求；返回响应对象（重定向自动跟随）"""
    last = None
    for _ in range(attempts):
        try:
            return urllib.request.urlopen(urllib.request.Request(url, headers=UA, method=method), timeout=timeout)
        except Exception as e:  # noqa: BLE001
            last = e
            time.sleep(3)
    raise last


def decode_lines(b64):
    txt = base64.b64decode(b64).decode("utf-8")
    return txt, txt.splitlines()


def verify(pubkey_b64, sig_b64, data, announced_version):
    """抛异常 = 无效；有效则返回 (信任注释, 密钥 id)"""
    _, pl = decode_lines(pubkey_b64)
    assert pl[0].startswith("untrusted comment"), "公钥首行异常"
    pb = base64.b64decode(pl[1])
    assert pb[:2] == b"Ed" and len(pb) == 42, "不是 Ed25519 公钥"
    key_id, key = pb[2:10], pb[10:42]

    _, sl = decode_lines(sig_b64)
    assert sl[0].startswith("untrusted comment"), "签名首行异常"
    b1 = base64.b64decode(sl[1])
    assert b1[:2] in (b"ED", b"Ed"), "签名算法不是 Ed25519"
    assert b1[2:10] == key_id, f"密钥 id 不符: 签名 {b1[2:10].hex()} / 公钥 {key_id.hex()}"
    sig = b1[10:]
    assert len(sig) == 64, "签名长度异常"
    assert sl[2].startswith(PREFIX_TC), "缺少 trusted comment"
    tc = sl[2][len(PREFIX_TC):]
    gs = base64.b64decode(sl[3])
    assert len(gs) == 64, "全局签名长度异常"

    msg = hashlib.blake2b(data, digest_size=64).digest() if b1[:2] == b"ED" else data
    pk = Ed25519PublicKey.from_public_bytes(key)
    pk.verify(sig, msg)  # InvalidSignature → 抛异常
    pk.verify(gs, sig + tc.encode("utf-8"))

    signed = next((f[len("version:"):] for f in tc.split("\t") if f.startswith("version:")), None)
    if signed is not None and signed.lstrip("v") != announced_version.lstrip("v"):
        raise ValueError(f"签名版本 {signed} ≠ 清单版本 {announced_version}")
    return tc, key_id.hex()


def check_remote_size(url, local_size):
    """用 HEAD 核对线上文件大小和本地文件一致；拿不到 Content-Length 就提示一下"""
    with request(url, method="HEAD") as r:
        remote = r.headers.get("Content-Length")
    if remote is None:
        return "（线上未报 Content-Length，大小未核对）"
    if int(remote) != local_size:
        raise ValueError(f"线上文件大小 {remote} ≠ 本地 {local_size}")
    return f"，线上大小一致"


def main():
    local, positional = {}, []
    it = iter(sys.argv[1:])
    for a in it:
        if a == "--local":
            platform, path = next(it).split("=", 1)
            local[platform] = path
        else:
            positional.append(a)
    manifest_path = positional[0] if positional else "updates/latest.json"
    conf_path = positional[1] if len(positional) > 1 else "crates/app/tauri.conf.json"
    manifest = json.load(open(manifest_path, encoding="utf-8"))
    pubkey = json.load(open(conf_path, encoding="utf-8"))["plugins"]["updater"]["pubkey"]
    ver = manifest["version"]
    rc = 0
    for platform, entry in manifest["platforms"].items():
        src = entry["url"]
        try:
            if platform in local:
                with open(local[platform], "rb") as f:
                    data = f.read()
                src = f"本地 {local[platform]}"
            else:
                with request(entry["url"]) as r:
                    data = r.read()
            tc, kid = verify(pubkey, entry["signature"], data, ver)
            note = check_remote_size(entry["url"], len(data)) if platform in local else ""
            print(f"  ✓ {platform}: 签名有效（{len(data) // 1024 // 1024} MB，key {kid}；{tc}）{note}")
        except Exception as e:  # noqa: BLE001
            rc = 1
            print(f"  ✗ {platform}: 失败 — {type(e).__name__}: {e}\n      来源: {src}")
    return rc


if __name__ == "__main__":
    sys.exit(main())
