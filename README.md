# 墨匣 InkVault

> 原内部代号 dtj（源自目录名），正式名 **墨匣 / InkVault**：墨 = 手稿，匣 = 上锁的匣子。

本地加密笔记保管库：SQLCipher 整库加密 · 启动密码 · 版本管理 · Joplin 导入。

## 安装（v0.1.0，amd64）

- 安装包：`sudo dpkg -i dtj_0.1.0_amd64.deb`（装完在应用菜单出现「dtj」，含 CLI 与 GUI）
- 便携版：解压 `dtj-v0.1.0-x86_64-linux.tar.gz`，直接运行其中的 `inkvault`（命令行）或 `inkvault-gui`（图形界面）
- 附件与 SHA256 见仓库的 Release 页面

# 开源协议

本项目以 **AGPL-3.0-or-later** 协议开源（见 [LICENSE](LICENSE)）：任何人可自由使用、
修改、分发，分发或将其作为网络服务提供时须以同协议开源修改内容。

Copyright (C) 2026 DTCloud

> dtj 可以读取/导入 Joplin 的数据格式以便用户迁移，本项目与 Joplin（JOPLIN SAS）
> 无隶属关系；Joplin® 是 JOPLIN SAS 的注册商标。

# Windows 构建

自动更新在 Windows 上完整支持（NSIS 静默安装模式），但 **Windows 安装包必须在 Windows 环境构建**（MSVC 工具链无法在 Linux 原生运行）。三条路：

1. **GitHub Actions CI（推荐，已配置）**：仓库带 [release-windows.yml](.github/workflows/release-windows.yml)——把仓库镜像到 GitHub、在网页设置三个 Secrets（`TAURI_SIGNING_PRIVATE_KEY` = 签名私钥全文、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` = 空串、`GITEE_TOKEN` = Gitee 令牌），Actions 页面手动运行即可：自动测试 → 构建 NSIS → 签名 → 附件回传 Gitee 发行版。
2. **Windows 机器**：装 [Rust](https://rustup.rs) + Windows 10/11（自带 WebView2），克隆仓库后：
   ```powershell
   $env:TAURI_SIGNING_PRIVATE_KEY_PATH = "$env:USERPROFILE\.config\inkvault-signing\inkvault.key"
   $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ""
   cargo build --release          # CLI: target/release/inkvault.exe
   cargo tauri build --bundles nsis   # 安装器: target/release/bundle/nsis/
   ```
   把 `InkVault_<版本>_x64-setup.exe` 与 `.exe.sig` 放进 `target/release/bundle/nsis/` 后跑发版脚本，会自动加入端点清单。
2. **Docker 交叉编译**（Linux 上）：`docker pull ghcr.io/tauri-apps/crosscompile-windows` 后按 [官方文档](https://v2.tauri.app/develop/windows/) 构建；镜像较大，需预留 ~10GB 磁盘。
3. **CI**（如 GitHub Actions 镜像仓库，公开仓库免费 Windows runner）：设置一次永久自动化。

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
- 发版人流程见 [scripts/release.sh](scripts/release.sh)（测试→构建→签名→上传→更新端点，一条命令）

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

# 同步（同步包：单文件加密快照，可放网盘/Syncthing 在设备间传递）
cargo run -p dtj-cli -- sync-export notes.dtj /sync目录/notes-20261227.dtjsync
# 另一台设备：展开成工作副本后正常编辑
cargo run -p dtj-cli -- sync-unpack /sync目录/notes-20261227.dtjsync notes-b.dtj
cargo run -p dtj-cli -- sync-export notes-b.dtj /sync目录/notes-b.dtjsync
# 回到 A 设备：合并 B 的包（远端较新者胜，输家内容自动存为 merge 版本）
cargo run -p dtj-cli -- sync-merge notes.dtj --bundle /sync目录/notes-b.dtjsync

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
# 产物：target/release/bundle/deb/dtj_0.1.0_amd64.deb
```

## 设计要点

- **密钥体系**：数据库用**随机 32 字节主密钥**加密（与密码无关）。主密码经 Argon2id（128 MiB / t=3 / p=4）派生 `password_key`，旁车 `<库>.kdf.json` 存 `pw_blob = master XOR password_key`——解锁时 XOR 还原主密钥；**改密码只重写这个 blob，秒改、不重加密**。恢复密钥是 12 词 BIP39 助记词（自带校验和防抄写错），`recovery_blob = master XOR SHA256(助记词熵)`——改密码不影响恢复。
- **密码重试节流**：解锁连续失败 5 次后递增锁定（5s → 30s → 2min → 10min，正确密码同样要等），计数随成功解锁清零、存于侧车。这是防「现场暴力试密码」的软措施——拷走文件离线爆破不受它影响，真正的防线是 Argon2id 成本 + 密码强度。
- **恢复密钥**：`init` 时一次性展示，不落盘明文；`recover` 重置主密码、`recovery-rotate` 重新生成（旧的失效）。丢失主密码 + 未备份助记词 + 未备份 kdf.json = 数据无法恢复。
- **版本管理**：每次保存/导入/新建/锁定检查点/恢复都生成版本；正文 zstd 压缩；恢复 = 生成新版本，永不覆盖历史。刻意不用 git（明文历史会泄露凭据）。
- **草稿与里程碑**：编辑中每 20 秒自动保存（更新正文与索引，不产生版本）；显式保存、锁定检查点才是版本里程碑。
- **回收站**：删除是软删除（路径移入 `.__trash/` 前缀），搜索/检查点/导出自动排除；恢复时若原路径被占则自动改名「(已恢复)」。schema 自动迁移（v1→v2 加回收站列、v2→v3 加 Joplin 合并基点列，打开旧库时生效）。
- **同步包（第一阶段）**：`sync-export` 导出**单文件自描述加密快照**（包头一行密钥参数 + SQLCipher 数据库字节，密码同保管库），放进网盘/Syncthing 即可在设备间传递，无需同步 SQLite 工作文件；`sync-unpack` 展开成工作副本，`sync-merge` 笔记级合并：`updated_time` 新者为正文，**输家内容自动存为 merge 版本**（双方永不丢字），删除/恢复的时间戳参与新旧判定，附件内容寻址幂等并入。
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
- [ ] 同步第二阶段（可选）：GUI 集成、定时自动导出、增量包
- [ ] 同步协议化（可选）：兼容 Joplin 同步目标或自有服务端
