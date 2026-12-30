#!/usr/bin/env bash
# 墨匣 InkVault 发版脚本
# 用法: scripts/release.sh <版本号>   （例如 scripts/release.sh 0.2.0）
#
# 前置条件:
#   1. Gitee 私人令牌: ~/.config/gitee-token（仓库主人账号，projects 权限）
#   2. GitHub 令牌: ~/.config/github-token（AppImage 放 GitHub Releases，需要 contents 读写）
#   3. 签名私钥: ~/.config/inkvault-signing/inkvault.key（无密码）
#   4. 工作区干净、main 已同步
#   5. python3 的 cryptography 包（校验端点清单的签名用）
# 流程: 测试 → 构建(release) → tauri 打包(deb+appimage, 自动签名)
#       → 创建 Gitee 发行版 → 上传 deb/签名到 Gitee、AppImage 到 GitHub Releases
#       → 更新仓库端点清单 → 用公钥校验清单 → 推送
# Windows 安装器不在这里构建：先把 main 推到 github 并手动触发 GitHub Actions
# （它会把 NSIS 安装器附到同名 Gitee 发行版），跑完再 `SKIP_UPLOAD=1 scripts/release.sh <版本>`
# 重算端点清单，才会含 windows 条目。
set -euo pipefail
cd "$(dirname "$0")/.."

VER="${1:?用法: scripts/release.sh <版本号>}"
TAG="v$VER"
REPO_API="https://gitee.com/api/v5/repos/zhongyifeng-git-reporter/dt_joplin"
KEY="$HOME/.config/inkvault-signing/inkvault.key"
TOKEN_FILE="$HOME/.config/gitee-token"
GH_TOKEN_FILE="$HOME/.config/github-token"
GH_REPO_API="https://api.github.com/repos/nebula-fortune/InkVault"
GH_UPLOAD_API="https://uploads.github.com/repos/nebula-fortune/InkVault"

# SKIP_UPLOAD=1：只重算并校验端点清单（CI 把 Windows 安装器传上去之后补 windows 条目时用）。
# 不测试、不打包——重打的 deb/AppImage 不是逐字节可复现的，拿新签名写清单会对不上已发布的文件；
# 而且 Gitee 附件接口不能按名字去重，整段重跑会在发行版里留下重复的 deb
SKIP="${SKIP_UPLOAD:-}"
if [ -z "$SKIP" ]; then
  [ -f "$KEY" ] || { echo "缺少签名私钥: $KEY"; exit 1; }
  [ -f "$TOKEN_FILE" ] || { echo "缺少 Gitee 令牌: $TOKEN_FILE"; exit 1; }
  TOKEN=$(cat "$TOKEN_FILE")
fi

echo "== 0) 版本一致性 =="
grep -q "version = \"$VER\"" Cargo.toml || { echo "请先把 Cargo.toml workspace.version 改成 $VER"; exit 1; }
grep -q "\"version\": \"$VER\"" crates/app/tauri.conf.json || { echo "请同步 crates/app/tauri.conf.json 的 version"; exit 1; }

DEB=""; APPIMAGE=""
if [ -n "$SKIP" ]; then
  echo "== 1-2) SKIP_UPLOAD=1：跳过测试和构建 =="
  # 本地若还留着上次打包的同版本产物，5b 校验时拿来代替下载（清单签名和它的 .sig 一致才会用）
  DEB=$(ls target/release/bundle/deb/*_${VER}_amd64.deb 2>/dev/null | head -1 || true)
  APPIMAGE=$(ls target/release/bundle/appimage/*_${VER}_amd64.AppImage 2>/dev/null | head -1 || true)
else
echo "== 1) 全量测试 =="
cargo test 2>&1 | grep -E 'FAILED' && { echo "测试失败"; exit 1; } || echo "测试通过"

echo "== 2) 构建 + 打包（签名自动进行） =="
# tauri-cli 只认 TAURI_SIGNING_PRIVATE_KEY = 私钥文件内容（*_PATH 变量在 2.11 里不生效，
# 会报「found a public key, but no private key」然后打出没有 .sig 的包）
export TAURI_SIGNING_PRIVATE_KEY="$(cat "$KEY")"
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
fi

if [ -z "$SKIP" ]; then
echo "== 3) 创建 Gitee 发行版（tag $TAG） =="
python3 - "$VER" "$REPO_API" "$TOKEN" << 'PYEOF'
import json, os, sys, urllib.error, urllib.request
ver, api, token = sys.argv[1], sys.argv[2], sys.argv[3]
# 更新内容：有 updates/notes-v<版本>.md 就用它（仓库里留档），没有就只写安装方法
notes_path = f"updates/notes-v{ver}.md"
notes = open(notes_path, encoding="utf-8").read().strip() if os.path.exists(notes_path) else ""
body = (f"墨匣 InkVault v{ver}\n\n" + (notes + "\n\n" if notes else "") + f"""## 安装

- Debian/Ubuntu：`sudo dpkg -i InkVault_{ver}_amd64.deb`（装完在应用菜单出现「InkVault」；deb 里只有图形界面）
- 任意 Linux：AppImage（在 [GitHub Releases](https://github.com/nebula-fortune/InkVault/releases/tag/v{ver})，
  超过了 Gitee 的附件上限）：`chmod +x InkVault_{ver}_amd64.AppImage && ./InkVault_{ver}_amd64.AppImage`
- Windows：`InkVault_{ver}_x64-setup.exe`，另有命令行版 `InkVault_{ver}_x64-cli.exe`
- 命令行 `inkvault`（Linux）：`cargo build --release -p dtj-cli`，产物 `target/release/inkvault`
""")
auth = {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}
def call(method, url, data=None):
    req = urllib.request.Request(url, data=data, method=method, headers=auth)
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.loads(r.read())
# 注意：Gitee 对不存在的 tag 返回 HTTP 200 + 正文 null（不是 404），所以要看 id 而不是等异常
d = None
try:
    d = call("GET", f"{api}/releases/tags/v{ver}")
except urllib.error.HTTPError as e:
    if e.code != 404:
        raise
if not (isinstance(d, dict) and d.get("id")):
    d = None
if d:
    print("发行版已存在（多半是 CI 先建的），复用 id:", d["id"])
    # CI 建的发行版说明很简短，换成完整的
    try:
        d = call("PATCH", f"{api}/releases/{d['id']}",
                 json.dumps({"name": f"InkVault v{ver}", "body": body}).encode())
        print("  发行版说明已更新")
    except urllib.error.HTTPError as e:
        print("  ⚠ 发行版说明更新失败（不影响发布）:", e.code)
if not d:
    d = call("POST", f"{api}/releases",
             json.dumps({"tag_name": f"v{ver}", "target_commitish": "main",
                         "name": f"InkVault v{ver}", "body": body, "prerelease": False}).encode())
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

# AppImage（约 110MB）超过 Gitee 附件上限，放 GitHub Releases；同名文件先删再传，重跑不报错
if [ -n "$APPIMAGE" ]; then
  if [ -f "$GH_TOKEN_FILE" ]; then
    python3 - "$VER" "$GH_REPO_API" "$GH_UPLOAD_API" "$(cat "$GH_TOKEN_FILE")" "$APPIMAGE" "$APPIMAGE.sig" << 'PYEOF'
import json, os, sys, urllib.error, urllib.request
ver, api, upload_api, token, appimage, sig = sys.argv[1:]
tag = f"v{ver}"
H = {"Authorization": f"Bearer {token}", "Accept": "application/vnd.github+json", "User-Agent": "inkvault-release"}
def call(method, url, data=None, headers=None):
    req = urllib.request.Request(url, data=data, method=method, headers={**H, **(headers or {})})
    with urllib.request.urlopen(req, timeout=900) as r:
        return json.loads(r.read() or b"null") if r.status != 204 else None
try:
    rel = call("GET", f"{api}/releases/tags/{tag}")
    print("GitHub 发行版已存在，复用 id:", rel["id"])
except urllib.error.HTTPError as e:
    if e.code != 404:
        raise
    rel = call("POST", f"{api}/releases", json.dumps({
        "tag_name": tag, "target_commitish": "main", "name": f"InkVault {tag}",
        "body": f"墨匣 InkVault v{ver}：AppImage（Linux 便携版）。deb / Windows 安装器见 Gitee 发行版。"
    }).encode(), {"Content-Type": "application/json"})
    print("GitHub 发行版已创建 id:", rel["id"])
existing = {a["name"]: a["id"] for a in rel.get("assets", [])}
for path in (appimage, sig):
    name = os.path.basename(path)
    if name in existing:
        call("DELETE", f"{api}/releases/assets/{existing[name]}")
        print(f"  删除旧附件 {name}")
    with open(path, "rb") as f:
        a = call("POST", f"{upload_api}/releases/{rel['id']}/assets?name={name}", f.read(),
                 {"Content-Type": "application/octet-stream"})
    print(f"  ↑ {name} ({a['size'] // 1024 // 1024} MB) → {a['browser_download_url']}")
PYEOF
  else
    echo "⚠ 没有 $GH_TOKEN_FILE：AppImage 没上传到 GitHub Releases，请手动上传，否则端点里的 AppImage 地址无效"
  fi
fi

# Windows 产物（可选）：若 target/release/bundle/nsis/ 下有 NSIS 安装器则一并上传
NSIS=$(ls target/release/bundle/nsis/*_${VER}_x64-setup.exe 2>/dev/null | head -1 || true)
if [ -n "$NSIS" ]; then
  upload "$NSIS" application/vnd.microsoft.portable-executable
  upload "$NSIS.sig" text/plain
else
  echo "（无 Windows NSIS 产物，跳过——Windows 构建见 README）"
fi

fi

echo "== 5) 更新端点清单 updates/latest.json =="
# 清单里的签名必须对应「已发布」的那份文件：本次刚打包上传的用本地 .sig，其余从发行版下载 .sig
# （signature 就是 .sig 文件内容：base64 包着的 minisign 文本，更新器自己解）
SIG_DEB=""; SIG_APP=""; SIG_NSIS=""
if [ -z "$SKIP" ]; then
  SIG_DEB=$(cat "$DEB.sig")
  [ -n "$APPIMAGE" ] && SIG_APP=$(cat "$APPIMAGE.sig")
  [ -f "target/release/bundle/nsis/InkVault_${VER}_x64-setup.exe.sig" ] \
    && SIG_NSIS=$(cat "target/release/bundle/nsis/InkVault_${VER}_x64-setup.exe.sig")
fi
PUB_DATE=$(date -u +%Y-%m-%dT%H:%M:%SZ)
python3 - "$VER" "$SIG_DEB" "$SIG_APP" "$SIG_NSIS" "$PUB_DATE" << 'PYEOF'
import base64, json, subprocess, sys, time, urllib.request
ver, sig_deb, sig_app, sig_nsis, date = sys.argv[1:]
# deb / NSIS（小文件）→ Gitee；AppImage（110MB，超 Gitee 100MB 附件上限）→ GitHub Releases
base_gitee = f"https://gitee.com/zhongyifeng-git-reporter/dt_joplin/releases/download/v{ver}"
base_github = f"https://github.com/nebula-fortune/InkVault/releases/download/v{ver}"
def fetch(url, attempts=3, timeout=60):
    last = None
    for _ in range(attempts):
        try:
            return urllib.request.urlopen(url, timeout=timeout).read()
        except Exception as e:
            last = e
            time.sleep(3)
    raise last
def looks_like_sig(s):
    try:
        return base64.b64decode(s, validate=True).decode().startswith("untrusted comment:")
    except Exception:
        return False
# 签名下载失败时沿用清单历史里的条目（同版本、同一下载地址），不让网络抖动把平台弄丢
def previous(platform, url):
    try:
        revs = subprocess.check_output(["git", "log", "-n", "20", "--format=%H", "--", "updates/latest.json"], text=True).split()
    except Exception:
        return None
    for rev in revs:
        try:
            p = json.loads(subprocess.check_output(["git", "show", f"{rev}:updates/latest.json"]))
        except Exception:
            continue
        e = p.get("platforms", {}).get(platform)
        if p.get("version") == ver and e and e.get("url") == url and looks_like_sig(e.get("signature", "")):
            return e
    return None
# 平台 → (文件名, 下载基址, 本次打包得到的本地签名)；Windows 安装器由 GitHub CI 附到发行版，
# CI 还没跑完时端点先不含 windows 条目，跑完后 `SKIP_UPLOAD=1` 重跑本脚本即可补上（发行版会复用）
artifacts = {
    # 更新器按安装形态先找 linux-x86_64-<installer>，找不到再退回 linux-x86_64
    "linux-x86_64-deb": (f"InkVault_{ver}_amd64.deb", base_gitee, sig_deb),
    "linux-x86_64-appimage": (f"InkVault_{ver}_amd64.AppImage", base_github, sig_app),
    "windows-x86_64": (f"InkVault_{ver}_x64-setup.exe", base_gitee, sig_nsis),
}
platforms = {}
for platform, (fname, base, local) in artifacts.items():
    entry = {"url": f"{base}/{fname}", "signature": local}
    if not local:
        try:
            s = fetch(f"{base}/{fname}.sig").decode().strip()
            if not looks_like_sig(s):
                raise ValueError("下到的内容不是 minisign 签名")
            entry["signature"] = s
            print(f"已下载 {platform} 的签名: {fname}.sig")
        except Exception as e:
            old = previous(platform, entry["url"])
            if old:
                entry = old
                print(f"⚠ {platform} 的签名下载失败（{e}），沿用清单历史里同版本的签名")
            else:
                print(f"{platform} 签名获取失败（端点将不含这一条）: {e}")
                continue
    platforms[platform] = entry
m = {"version": ver, "notes": f"墨匣 InkVault v{ver}", "pub_date": date, "platforms": platforms}
with open("updates/latest.json", "w", encoding="utf-8") as f:
    f.write(json.dumps(m, ensure_ascii=False, indent=2))
print("端点清单平台:", ", ".join(platforms))
PYEOF

echo "== 5b) 按公钥校验端点清单（和更新器的校验一致；有同签名的本地文件就用本地的并核对线上大小，否则按清单 URL 下载） =="
VERIFY_ARGS=()
manifest_sig() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["platforms"].get(sys.argv[2], {}).get("signature", ""))' updates/latest.json "$1"; }
for pair in "linux-x86_64-deb:$DEB" "linux-x86_64-appimage:$APPIMAGE"; do
  p=${pair%%:*}; f=${pair#*:}
  if [ -n "$f" ] && [ "$(cat "$f.sig")" = "$(manifest_sig "$p")" ]; then
    VERIFY_ARGS+=(--local "$p=$f")
  fi
done
python3 scripts/verify_manifest.py updates/latest.json crates/app/tauri.conf.json "${VERIFY_ARGS[@]}"

echo "== 6) 提交并推送端点清单 =="
git add updates/latest.json
if git diff --cached --quiet; then
  echo "端点清单无变化"
else
  git commit -m "chore: 更新端点清单 → v$VER"
fi
git push
echo "✅ v$VER 发布完成: https://gitee.com/zhongyifeng-git-reporter/dt_joplin/releases/tag/$TAG"
