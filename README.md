# 墨匣 InkVault

> 原内部代号 dtj（源自目录名），正式名 **墨匣 / InkVault**：墨 = 手稿，匣 = 上锁的匣子。

本地加密笔记保管库：SQLCipher 整库加密 · 启动密码 · 版本管理 · Joplin 导入。

## 安装（v0.3.0，amd64）

- Debian/Ubuntu：`sudo dpkg -i InkVault_0.3.0_amd64.deb`（Gitee Release 页面下载；装完在应用菜单出现「InkVault」）。deb 里只有图形界面，命令行 `inkvault` 用 `cargo build --release -p dtj-cli` 自行构建
- 任意 Linux 发行版：AppImage（放在 [GitHub Releases](https://github.com/nebula-fortune/InkVault/releases)，因为超过了 Gitee 的附件大小上限）
- Windows：`InkVault_0.3.0_x64-setup.exe`（Gitee Release 页面），另有命令行版 `InkVault_0.3.0_x64-cli.exe`
- 图形界面自带自动更新（启动时静默检查，也可点「检查更新」）；命令行 `inkvault check-update` 查看有没有新版本
- 首次使用：命令行 `inkvault init ~/notes.dtj` 建库并导入 Joplin；多台设备同步见下文

# 开源协议

本项目以 **AGPL-3.0-or-later** 协议开源（见 [LICENSE](LICENSE)）：任何人可自由使用、
修改、分发，分发或将其作为网络服务提供时须以同协议开源修改内容。

Copyright (C) 2026 DTCloud

> dtj 可以读取/导入 Joplin 的数据格式以便用户迁移，本项目与 Joplin（JOPLIN SAS）
> 无隶属关系；Joplin® 是 JOPLIN SAS 的注册商标。

# Windows 构建

自动更新在 Windows 上完整支持（NSIS 静默安装模式），但 **Windows 安装包必须在 Windows 环境构建**（MSVC 工具链无法在 Linux 原生运行）。三条路：

1. **GitHub Actions CI（推荐，已配置）**：仓库带 [release-windows.yml](.github/workflows/release-windows.yml)——把仓库镜像到 GitHub、在网页设置三个 Secrets（`TAURI_SIGNING_PRIVATE_KEY` = 签名私钥全文、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` = 空串、`GITEE_TOKEN` = Gitee 令牌），Actions 页面手动运行即可：自动测试 → 构建 NSIS → 签名 → 附件回传同名的 Gitee 发行版。CI 跑完后再执行一次 `SKIP_UPLOAD=1 scripts/release.sh <版本>`：只重算端点清单（签名取发行版上已发布的 `.sig`，并用公钥逐平台校验），Windows 条目才会出现。
2. **Windows 机器**：装 [Rust](https://rustup.rs) + Windows 10/11（自带 WebView2），克隆仓库后：
   ```powershell
   # 注意是私钥文件内容，不是路径：新版 tauri-cli 不认 TAURI_SIGNING_PRIVATE_KEY_PATH
   $env:TAURI_SIGNING_PRIVATE_KEY = Get-Content -Raw "$env:USERPROFILE\.config\inkvault-signing\inkvault.key"
   $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""
   cargo build --release          # CLI: target/release/inkvault.exe
   cargo tauri build --bundles nsis   # 安装器: target/release/bundle/nsis/
   ```
   把 `InkVault_<版本>_x64-setup.exe` 与 `.exe.sig` 放进 `target/release/bundle/nsis/` 后跑发版脚本，会自动加入端点清单。
3. **Docker 交叉编译**（Linux 上）：`docker pull ghcr.io/tauri-apps/crosscompile-windows` 后按 [官方文档](https://v2.tauri.app/develop/windows/) 构建；镜像较大，需预留 ~10GB 磁盘。

注意：签名私钥（`inkvault.key`）在 Windows 机器上使用时同样不要提交进仓库。

# 构建

```sh
cargo build --release
```

## 自动更新（GUI）

GUI 内置更新器（minisign 签名校验，不可绕过）：

- **检查**：主界面「⬇ 检查更新」按钮，启动后也会静默检查一次（发现新版本弹提示）
- **安装**：确认后下载并安装（deb 走 `dpkg -i`，会弹系统授权窗口；AppImage 直接替换），完成后自动重启
- **端点**：仓库内的 [updates/latest.json](updates/latest.json)（发版脚本自动更新），CLI 也可 `inkvault check-update` 手动查看
- 发版人流程见 [scripts/release.sh](scripts/release.sh)（测试→构建→签名→上传→更新端点→公钥校验，一条命令）；想单独核对线上清单，跑 `python3 scripts/verify_manifest.py`

# 默认保管库

所有命令的保管库路径都**可以省略**：程序会记住上次使用的保管库（存在
`~/.config/dtj/config.json`，只记路径不涉密），下次直接：

```sh
cargo run -p dtj-cli -- stats          # 省略路径 = 上次使用的保管库
cargo run -p dtj-cli -- init           # 省略路径 = ~/notes.dtj
```

GUI 启动时也会自动预填上次的保管库文件，只需要输入密码。

# 常用命令

```sh
# 创建保管库（提示设置主密码，并一次性展示 12 词恢复密钥；--no-recovery 可跳过）
cargo run -p dtj-cli -- init notes.dtj

# 先看看 Joplin 库里有什么（只统计，不写入）
cargo run -p dtj-cli -- import-joplin --db ~/.config/joplin-desktop/database.sqlite \
    --resources ~/.config/joplin-desktop/resources --dry-run

# 真正导入（先解锁保管库）。可以重复执行：按 Joplin 笔记 id 对账，修改像 git 一样依次叠加，不会产生重复记录
cargo run -p dtj-cli -- import-joplin --vault notes.dtj \
    --db ~/.config/joplin-desktop/database.sqlite \
    --resources ~/.config/joplin-desktop/resources

# 搜索 / 浏览
cargo run -p dtj-cli -- search notes.dtj 服务器密码
cargo run -p dtj-cli -- notes notes.dtj
cargo run -p dtj-cli -- show notes.dtj "工作/项目A/会议记录.md"

# 版本管理
cargo run -p dtj-cli -- versions notes.dtj "工作/项目A/会议记录.md"
cargo run -p dtj-cli -- show-version notes.dtj "工作/项目A/会议记录.md" --seq 3
cargo run -p dtj-cli -- snapshot notes.dtj "工作/项目A/会议记录.md" --name 修改前
cargo run -p dtj-cli -- restore notes.dtj "工作/项目A/会议记录.md" --seq 1

# 检查某个 Joplin 库的修订 diff 能否回放（只读源库，输出统计）
cargo run -p dtj-cli -- check-revisions --db ~/.config/joplin-desktop/database.sqlite

# 导出为普通文件夹（Markdown + attachments，Obsidian 可直接打开）
cargo run -p dtj-cli -- export notes.dtj ./exported

# 编辑（$EDITOR；保存即生成版本快照）
VISUAL=vim cargo run -p dtj-cli -- edit notes.dtj "工作/项目A/会议记录.md"
cargo run -p dtj-cli -- new notes.dtj "工作/新笔记"
cargo run -p dtj-cli -- checkpoint notes.dtj        # 为未快照的改动补检查点
cargo run -p dtj-cli -- delete notes.dtj "工作/旧笔记"   # 软删除（进回收站，可恢复）
cargo run -p dtj-cli -- trash notes.dtj             # 列出回收站
cargo run -p dtj-cli -- undelete notes.dtj "工作/旧笔记"  # 从回收站恢复

# 同步：配一个所有设备都能访问的「哑存储」目标（文件夹或 WebDAV），sync 一条命令拉取 + 合并 + 推送
cargo run -p dtj-cli -- sync-setup notes.dtj --kind filesystem --dir /home/me/Sync/inkvault --device laptop
cargo run -p dtj-cli -- sync-setup notes.dtj --kind webdav --url https://cloud.example.com/dav/inkvault --user me   # 密码会提示输入
cargo run -p dtj-cli -- sync notes.dtj          # 拉取其他设备的修改并三路合并，再推送本机状态
cargo run -p dtj-cli -- sync-test notes.dtj     # 测试连接
cargo run -p dtj-cli -- sync-target notes.dtj   # 查看目标 / 设备名 / 上次同步（密码不显示）
# 新设备：从目标上最新的同步包建库（目标里有多个保管库时加 --vault-id；GUI 在解锁界面点「从同步目标建库」即可）
cargo run -p dtj-cli -- sync-clone ~/notes.dtj --kind filesystem --dir /home/me/Sync/inkvault --device desktop
# 手动传递（可选）：导出单个同步包文件，另一台设备合并
cargo run -p dtj-cli -- sync-export notes.dtj /tmp/notes.dtjsync
cargo run -p dtj-cli -- sync-merge notes.dtj /tmp/notes.dtjsync

# 其他
cargo run -p dtj-cli -- stats          # 也可省略 notes.dtj（用上次使用的）
cargo run -p dtj-cli -- passwd notes.dtj            # 改密码：立即生效，无需重加密
cargo run -p dtj-cli -- recover notes.dtj           # 忘记主密码：用 12 词恢复密钥重置
cargo run -p dtj-cli -- recovery-rotate notes.dtj   # 重新生成恢复密钥（旧的失效）

# GUI（Tauri 2，前端为纯静态 HTML/JS，编译期嵌入，无需 Node）
cargo run -p dtj-app
# 空闲自动锁定秒数（默认 600，0 = 关闭）；锁定时会先为未保存改动做检查点
DTJ_IDLE_LOCK_SECS=300 cargo run -p dtj-app
# 关闭窗口 = 隐藏到托盘（隐藏前自动锁定）；托盘菜单：显示窗口 / 立即锁定 / 退出

# 打包（产出 deb 安装包，需要 tauri-cli：cargo install tauri-cli --locked）
cargo tauri build --bundles deb
# 产物：target/release/bundle/deb/InkVault_0.3.0_amd64.deb
```

## 设计要点

- **密钥体系**：数据库用**随机 32 字节主密钥**加密（与密码无关）。主密码经 Argon2id（128 MiB / t=3 / p=4）派生 `password_key`，旁车 `<库>.kdf.json` 存 `pw_blob = master XOR password_key`——解锁时 XOR 还原主密钥；**改密码只重写这个 blob，秒改、不重加密**。恢复密钥是 12 词 BIP39 助记词（自带校验和防抄写错），`recovery_blob = master XOR SHA256(助记词熵)`——改密码不影响恢复。
- **密码重试节流**：解锁连续失败 5 次后递增锁定（5s → 30s → 2min → 10min，正确密码同样要等），计数随成功解锁清零、存于侧车。这是防「现场暴力试密码」的软措施——拷走文件离线爆破不受它影响，真正的防线是 Argon2id 成本 + 密码强度。
- **恢复密钥**：`init` 时一次性展示，不落盘明文；`recover` 重置主密码、`recovery-rotate` 重新生成（旧的失效）。丢失主密码 + 未备份助记词 + 未备份 kdf.json = 数据无法恢复。
- **版本管理**：每次保存/导入/新建/锁定检查点/恢复都生成版本；正文 zstd 压缩；恢复 = 生成新版本，永不覆盖历史。刻意不用 git（明文历史会泄露凭据）。
- **草稿与里程碑**：编辑中每 20 秒自动保存（更新正文与索引，不产生版本）；显式保存、锁定检查点才是版本里程碑。
- **回收站**：删除是软删除（路径移入 `.__trash/` 前缀），搜索/检查点/导出自动排除；恢复时若原路径被占则自动改名「(已恢复)」。schema 自动迁移（v1→v2 加回收站列、v2→v3 加 Joplin 合并基点列、v3→v4 加同步基点列与同步状态表，打开旧库时生效）。
- **同步目标（和 Joplin 同步目标同一个思路：哑存储 + 本地逻辑）**：目标是一个文件夹（NAS 共享、Syncthing、OneDrive/Dropbox 桌面客户端的同步文件夹）或 WebDAV 目录（Nextcloud、坚果云等）。墨匣往 `<目标>/inkvault-<保管库id>/` 追加上传**同步包**（整库加密快照，保留最近 10 个），不用锁、不怕并发推送；拉取 = 把没见过的包按时间从旧到新逐个合并。**内容没变就不上传**（内容指纹随包传播，克隆出来的设备不会重复推）。目标配置（含 WebDAV 密码）只存在加密库里；上传前会把配置从包里擦掉——服务器密码不会上传到服务器本身。WebDAV 这条路除了测试里的回环 mock，还对着一个独立的 RFC 4918 实现（WsgiDAV，Basic 认证）跑通过两台设备的完整流程和 GUI 建库。
- **设备间合并是 git 式的三路合并**：共同基点 = 两台设备版本历史里最近的共同正文（相当于 merge-base，每台设备当过「当前正文」的内容都在历史里），所以不看时间、`updated_time` 被拨乱也不影响。两边改的不是同一处 → 自动合并成一个新版本；改了同一处 → 用 `<<<<<<< 设备A / ======= / >>>>>>> 设备B` 标记保留双方（按设备名排序，两台设备合并同一个冲突得到逐字相同的结果，不会互相覆盖、来回翻转）。冲突标记没处理时本机视为「没有新修改」：另一台设备处理好之后这边自动跟上；对方先合并了同一个冲突就直接采用对方的结果，不套娃；落后好几个包时拿冲突前本机的那一版和最新的包重新合并，本机修改不丢。回收站/恢复/标题/待办这些状态仍按 `updated_time` 新者传递；附件内容寻址幂等并入；版本按（时间, 正文）去重搬入。**别的保管库的包混进目录会明确报错、不合并。** GUI：解锁后同步一次、保存 30 秒后自动同步、每 15 分钟（可调）同步，网络请求期间不占会话锁；**新设备不用命令行**——解锁界面点「从同步目标建库」，填和别的设备一样的目标（文件夹 / WebDAV）和主密码即可，目标上有多个保管库时列出来选，建好的库直接解锁并自动同步（设备名默认用本机主机名，不沿用包里带来的）。带冲突标记的笔记在顶部提示条列出、点击即打开。**处理冲突不用手改标记**：带标记的笔记在阅读视图里把每处冲突分成两栏、标着是哪台设备改的（本机的一边标「本机」），每栏有「✓ 采用这边」按钮，点一下就以那一版保存成新版本，其余冲突块原样保留，要手改再进编辑；在一台设备上处理好之后其他设备自动跟上，同一次拉取里已被后面的包解决的冲突也不会再报出来。合并只重建内容真变了的笔记的搜索索引：真实库（365 篇笔记、4.5 MB 的包）拉取合并约 0.7 秒，全量重建索引时要 4 秒左右。schema v3→v4 加 `sync_base` 列与 `sync_seen` / `sync_pending` 表。
- **版本对比**：CLI `diff` 命令 / GUI 历史面板（版本列表 → 彩色 unified diff → 一键恢复，恢复不丢历史无需确认）。
- **Joplin 修订回放**：diff-match-patch JSON 补丁按 `parent_id` 链精确重建（位置按 UTF-16 码元，与 JS 实现一致）。正向断链时以当前正文为链末真值**反向回放**补丁链，两段状态并集拼接（每步严格校验，绝不猜测）；仍无法对齐的笔记标记 partial 并保留原始 diff。真实库实测：22/23 笔记完整（69 个历史版本，3 条靠反向救回）。
- **重复导入 Joplin（git 的做法：修改依次叠加）**：`import-joplin` 可以反复执行（Joplin 里又改了东西之后再导一次即可）。按 Joplin 笔记 id（`imported_from`）对账，历史是一条链，任何修改都接在最新版本后面，不产生重复记录、也不搞「谁新谁赢」。共同基点 = 上次对账时 Joplin 的正文（`notes.joplin_base`，老库从历史里的导入快照自动推导），于是「谁改了什么」看内容就知道：Joplin 没改 → 不动；墨匣没改 → 更新到 Joplin 的版本；**两边都改了 → 三路合并成新版本**——改的不是同一处自动合并（`diffy`），改了同一处就像 git 一样用 `<<<<<<< 墨匣 / ======= / >>>>>>> Joplin` 标记把双方都留在正文里，导入报告会列出需要手动处理的笔记。之前导入过、现在进了 Joplin 回收站的笔记：墨匣没改过就跟着移入墨匣回收站，改过则保留（git 的 modify/delete 冲突）；Joplin 里彻底删除的笔记保持不动。标题、待办状态、所在笔记本这些墨匣改不了的字段始终跟 Joplin。历史版本按（修订时间, 正文）去重，不会重复写入。旧版重复导入留下的多条记录会在下次导入时把各副本的修改叠加成一条。整个导入在一个事务里，中途失败整体回滚。
- **搜索**：jieba 预分词 + FTS5，索引在加密库内；`PRAGMA temp_store = MEMORY` 避免明文临时文件。
- **导出**：只导出当前版本为明文文件夹；Joplin 笔记链接改写为 Obsidian 双链，附件引用改写为相对路径。

## 路线

- [x] 核心：建库/解锁/改密码（秒改）、恢复密钥（recover / recovery-rotate）、Joplin 导入、jieba+FTS5 搜索、版本快照/恢复、文件夹导出
- [x] 编辑与新建：CLI（$EDITOR）+ GUI（textarea），保存即版本；锁定/空闲超时自动检查点
- [x] GUI 预览：附件图片（data URI）、笔记内链接跳转
- [x] 历史面板：版本列表、彩色 diff 对比、一键恢复；草稿自动保存（20s）
- [x] 回收站：软删除/恢复/撞名自动改名，schema v1→v2 自动迁移
- [x] 托盘：关闭即隐藏（隐藏前自动锁定），菜单 显示/锁定/退出
- [x] Joplin 修订 diff 回放：正向 + **反向回补**（22/23 完整，1 条 partial 保留原始 diff）
- [x] Joplin 重复导入：git 的做法——按内容三路合并、修改在最新版本上依次叠加；冲突用标记保留双方
- [x] GUI 最小版（Tauri 2）：解锁/恢复解锁、三栏布局、Markdown 阅读、搜索、空闲自动锁定（看门狗线程）
- [x] 打包：deb 安装包（tauri-cli，含 Description/图标/.desktop）
- [x] 同步第一阶段：自描述加密同步包（export/unpack/merge，笔记级合并冲突双保留）
- [x] 同步目标：文件系统 / WebDAV 哑存储，追加式同步包日志，`sync` 一条命令拉取-合并-推送；设备间 git 式三路合并（版本历史求基点、冲突标记按设备名对称、待处理冲突跟踪）；GUI 自动同步 + 设置浮层 + 冲突提示条
- [x] GUI 解锁界面「从同步目标建库」：新设备只装 GUI 也能上手同步（列出目标上的保管库、下载最新包展开、直接解锁）
- [x] 冲突处理体验：GUI 把每处冲突分栏显示（标设备名、本机标记）+「采用这边」一键解决；合并只重建改动笔记的索引（真实库 4 秒 → 0.7 秒）
- [ ] 同步后续（可选）：增量同步包、OneDrive/Dropbox 原生 API、兼容 Joplin 同步目标或自有服务端
