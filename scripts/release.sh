#!/usr/bin/env bash
# 墨匣 InkVault 发版脚本
# 用法: scripts/release.sh <版本号>   （例如 scripts/release.sh 0.2.0）
#
# 前置条件:
#   1. Gitee 私人令牌: ~/.config/gitee-token（仓库主人账号，projects 权限）
#   2. 签名私钥: ~/.config/inkvault-signing/inkvault.key（无密码）
#   3. 工作区干净、main 已同步
# 流程: 测试 → 构建(release) → tauri 打包(deb+appimage, 自动签名)
#       → 创建 Gitee 发行版 → 上传产物 → 更新仓库端点清单 → 推送
set -euo pipefail
cd "$(dirname "$0")/.."

VER="${1:?用法: scripts/release.sh <版本号>}"
TAG="v$VER"
REPO_API="https://gitee.com/api/v5/repos/zhongyifeng-git-reporter/dt_joplin"
KEY="$HOME/.config/inkvault-signing/inkvault.key"
TOKEN_FILE="$HOME/.config/gitee-token"

[ -f "$KEY" ] || { echo "缺少签名私钥: $KEY"; exit 1; }
[ -f "$TOKEN_FILE" ] || { echo "缺少 Gitee 令牌: $TOKEN_FILE"; exit 1; }
TOKEN=$(cat "$TOKEN_FILE")

echo "== 0) 版本一致性 =="
grep -q "version = \"$VER\"" Cargo.toml || { echo "请先把 Cargo.toml workspace.version 改成 $VER"; exit 1; }
grep -q "\"version\": \"$VER\"" crates/app/tauri.conf.json || { echo "请同步 crates/app/tauri.conf.json 的 version"; exit 1; }

echo "== 1) 全量测试 =="
cargo test 2>&1 | grep -E 'FAILED' && { echo "测试失败"; exit 1; } || echo "测试通过"

echo "== 2) 构建 + 打包（签名自动进行） =="
export TAURI_SIGNING_PRIVATE_KEY_PATH="$KEY"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
cargo build --release
cargo tauri build --bundles deb

DEB=$(ls target/release/bundle/deb/*_${VER}_amd64.deb | head -1)
APPIMAGE=""
echo "-- AppImage（可选，需要联网下载 linuxdeploy；失败不阻断发版） --"
if cargo tauri build --bundles appimage; then
  APPIMAGE=$(ls target/release/bundle/appimage/*_${VER}_amd64.AppImage | head -1)
  echo "AppImage: $APPIMAGE"
else
  echo "⚠ AppImage 打包失败，跳过（本次发行版仅 deb；自动更新对 deb 安装完全可用）"
fi
echo "产物: $DEB / ${APPIMAGE:-（无 AppImage）}"

echo "== 3) 创建 Gitee 发行版（tag $TAG） =="
python3 - "$VER" "$REPO_API" "$TOKEN" << 'PYEOF'
import json, sys, urllib.request
ver, api, token = sys.argv[1], sys.argv[2], sys.argv[3]
body = f"""墨匣 InkVault v{ver}

安装（amd64）：
- deb：`sudo dpkg -i InkVault_{ver}_amd64.deb`
- AppImage：`chmod +x InkVault_{ver}_amd64.AppImage && ./InkVault_{ver}_amd64.AppImage`
- 便携 CLI：`cargo build --release -p dtj-cli`，产物 target/release/inkvault（deb 里只有 GUI）
- 多台设备同步：在「同步设置」里填同一个文件夹 / WebDAV 目标；新设备在解锁界面点「从同步目标建库」
"""
import urllib.error
try:
    req = urllib.request.Request(f"{api}/releases/tags/v{ver}",
        headers={"Authorization": f"Bearer {token}"})
    d = json.load(urllib.request.urlopen(req, timeout=60))
    print("发行版已存在，复用 id:", d["id"])
except urllib.error.HTTPError as e:
    if e.code != 404:
        raise
    req = urllib.request.Request(
        f"{api}/releases",
        data=json.dumps({"tag_name": f"v{ver}", "target_commitish": "main",
                         "name": f"InkVault v{ver}", "body": body, "prerelease": False}).encode(),
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
    d = json.load(urllib.request.urlopen(req, timeout=60))
    print("发行版已创建 id:", d["id"])
open("/tmp/inkvault-release-id", "w").write(str(d["id"]))
PYEOF
REL_ID=$(cat /tmp/inkvault-release-id)

echo "== 4) 上传产物与签名 =="
upload() { # $1=文件 $2=内容类型
  curl -sS -m 600 -X POST -H "Authorization: Bearer $TOKEN" \
    -F "file=@$1" \
    "$REPO_API/releases/$REL_ID/attach_files" | grep -o '"browser_download_url":"[^"]*"' | head -1
  echo "  ↑ $(basename "$1")"
}
upload "$DEB" application/vnd.debian.binary-package
upload "$DEB.sig" text/plain
if [ -n "$APPIMAGE" ]; then
  upload "$APPIMAGE" application/vnd.appimage
  upload "$APPIMAGE.sig" text/plain
fi

# Windows 产物（可选）：若 target/release/bundle/nsis/ 下有 NSIS 安装器则一并上传
NSIS=$(ls target/release/bundle/nsis/*_${VER}_x64-setup.exe 2>/dev/null | head -1 || true)
if [ -n "$NSIS" ]; then
  upload "$NSIS" application/vnd.microsoft.portable-executable
  upload "$NSIS.sig" text/plain
else
  echo "（无 Windows NSIS 产物，跳过——Windows 构建见 README）"
fi

echo "== 5) 更新端点清单 updates/latest.json =="
SIG_DEB=$(cat "$DEB.sig")
SIG_APP=$(if [ -n "$APPIMAGE" ]; then cat "$APPIMAGE.sig"; fi)
PUB_DATE=$(date -u +%Y-%m-%dT%H:%M:%SZ)
python3 - "$VER" "$SIG_DEB" "$SIG_APP" "$PUB_DATE" << 'PYEOF'
import json, sys, os
ver, sig_deb, sig_app, date = sys.argv[1:]
# deb/NSIS（小文件）→ Gitee；AppImage（110MB，超 Gitee 100MB 附件上限）→ GitHub Releases
base_gitee = f"https://gitee.com/zhongyifeng-git-reporter/dt_joplin/releases/download/v{ver}"
base_github = f"https://github.com/nebula-fortune/InkVault/releases/download/v{ver}"
m = {
    "version": ver,
    "notes": f"墨匣 InkVault v{ver}",
    "pub_date": date,
    "platforms": {
        # 更新器按安装形态先找 linux-x86_64-<installer>，找不到再退回 linux-x86_64
        "linux-x86_64-deb": {
            "url": f"{base_gitee}/InkVault_{ver}_amd64.deb",
            "signature": sig_deb,
        },
        **({"linux-x86_64-appimage": {
            "url": f"{base_github}/InkVault_{ver}_amd64.AppImage",
            "signature": sig_app,
        }} if sig_app else {}),
        **({"windows-x86_64": {
            "url": f"{base_gitee}/InkVault_{ver}_x64-setup.exe",
            "signature": sig_nsis,
        }} if sig_nsis else {}),
    },
}
# Windows NSIS 产物存在时（CI/Windows 机器构建后放入 target/release/bundle/nsis/）加条目
sig_nsis = ""
nsis_sig = f"target/release/bundle/nsis/InkVault_{ver}_x64-setup.exe.sig"
if os.path.exists(nsis_sig):
    sig_nsis = open(nsis_sig, encoding="utf-8").read()
else:
    # CI 已把 NSIS 产物附到发行版；本地没有就从 Gitee 公开下载链接拉 sig
    import urllib.request as _u
    try:
        url = f"https://gitee.com/zhongyifeng-git-reporter/dt_joplin/releases/download/v{ver}/InkVault_{ver}_x64-setup.exe.sig"
        sig_nsis = _u.urlretrieve(url)[0].decode() if False else _u.urlopen(url, timeout=60).read().decode()
        print("已从 Gitee 下载 NSIS 签名用于端点清单")
    except Exception as e:
        print("NSIS 签名下载失败（端点将不含 windows 条目）:", e)
if sig_nsis:
    m["platforms"]["windows-x86_64"] = {
        "url": f"{base}/InkVault_{ver}_x64-setup.exe",
        "signature": open(nsis_sig, encoding="utf-8").read(),
    }
open("updates/latest.json", "w", encoding="utf-8").write(json.dumps(m, ensure_ascii=False, indent=2))
print("端点清单平台:", ", ".join(m["platforms"].keys()))
PYEOF

echo "== 6) 提交并推送端点清单 =="
git add updates/latest.json
git commit -m "chore: 更新端点清单 → v$VER"
git push
echo "✅ v$VER 发布完成: https://gitee.com/zhongyifeng-git-reporter/dt_joplin/releases/tag/$TAG"
echo "（AppImage 的下载 URL 需与端点清单核对一次：uploads 里 AppImage 的 browser_download_url 若因文件名不同而不同，请手动改 updates/latest.json 后再推）"
