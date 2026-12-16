# vsm

多账号运营工作台。C 端是操作员客户端；S 端持有平台账号的登录态与浏览器内核，所有对目标站点的操作都在 S 端发生。

- **C 端**：`client/`，Rust + [Rune](https://github.com/anomalyco/rune)（GPU 渲染 UI）。
- **S 端**：`crates/vsm-server`，Rust（axum + tokio），生产以 Docker 镜像部署。
- **共享**：`crates/vsm-core`，两端共用的数据模型与协议定义。

架构约定见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。一句话：**有副作用的动作只在 S 端发生；C 端读本地副本，只上行语义化意图。**

## 仓库结构

```
Cargo.toml                      S 端 workspace（vsm-core + vsm-server）
crates/vsm-core/                共享模型与协议
crates/vsm-server/              S 端服务
client/Cargo.toml               C 端 workspace，pin 了 Rune rev 与 [patch.crates-io]
client/crates/vsm-client/       C 端工作台（Rune）
client/crates/vsm-poc/          风险点验证台（临时，不进产品 exe）
Dockerfile                      S 端生产镜像（只构建 vsm-server）
.github/workflows/              CI
docs/ARCHITECTURE.md            架构约定
```

`client/` 是独立 workspace：Rune 还在预发布，S 端（尤其是生产镜像）不该被它的解析和编译牵连。

## CI

**所有检查与构建都在 GitHub Actions 上跑，本地不跑 fmt / clippy / test / build。**

| 触发 | workflow | 结果 |
|---|---|---|
| push 到 `main`、PR | `ci.yml` | 只做检查：fmt / clippy / test（S 端 ubuntu，C 端 windows） |
| push tag `v*` | `release.yml` | 正式 GitHub Release + 镜像 `:<tag>` 与 `:latest` |
| 移动 tag `dev` | `dev.yml` | 覆盖 `dev` 预发布里的同名制品 + 镜像 `:dev` |
| 手动触发 | `fmt.yml` | 在 GitHub 上跑 `cargo fmt` 并提交（本地不格式化） |

### 制品

| 名称 | 说明 |
|---|---|
| `vsm-client-windows-x86_64.exe` | C 端工作台（Windows） |
| `vsm-server-windows-x86_64.exe` | S 端，本地测试用 |
| `vsm-poc-windows-x86_64.exe` | 风险点验证台（临时） |
| `vsm-setup-windows-x86_64.exe` | 自解压安装包（三个 exe + 启动脚本 + 桌面快捷方式） |
| `SHA256SUMS.txt` | 所有 exe 的校验和 |
| `ghcr.io/<owner>/vsm-server:<tag>` | S 端生产镜像 |

### 发版

```sh
git tag v0.1.0
git push origin v0.1.0
```

### 触发 dev 覆盖构建

```sh
git tag -f dev
git push -f origin dev
```

`dev` 是移动 tag：每次强制推送都会重新构建，并覆盖 `dev` 预发布里的同名制品和 `:dev` 镜像。同一时刻只保留最新一次构建（`concurrency` 会取消旧的）。

## 升级 Rune

`client/Cargo.toml` pin 了 Rune 的 rev，并原样复制了它根 `Cargo.toml` 的 `[patch.crates-io]` 列表。升级时：

1. `git show <新 rev>:Cargo.toml`，确认 `[patch.crates-io]` 的 crate 列表。
2. 把 `client/Cargo.toml` 里所有 `rev` 和 crate 列表一起对齐。URL 与 rev 必须完全一致，否则 cargo 会跳过 patch，或者编译出两份 Rune。
3. `cargo check`，确认没有 `Patch ... was not used` 警告。

## vsm-poc 验证台

`vsm-poc-windows-x86_64.exe` 三个标签页，分别验中文输入法、十万行表格虚拟滚动、视频播放。

视频默认播公开样片，点播放才开始拉流。换成自己的代理地址：

```sh
$env:VSM_POC_VIDEO = "http://127.0.0.1:8080/media/abc?token=xxx"
.\vsm-poc-windows-x86_64.exe
```

代理必须同源或带 CORS，鉴权参数放 query——Rune 的 media 元素发不了自定义 header。

## 媒体代理（视频 POC 联调）

C 端不直连目标站点域名，图片和视频一律经 S 端回源：`GET /api/v1/media?url=<urlencoded>`

- 鉴权放 query：设了 `VSM_MEDIA_TOKEN` 就必须带 `?token=`，不设置则不校验（仅限本地）。
- 上游白名单：`VSM_MEDIA_ALLOW`，逗号分隔的域名后缀，默认 `commondatastorage.googleapis.com`。
- 透传 Range，流式转发，不缓冲整个文件；上游状态码原样回传。

本地联调（两个终端，都用 dev 包里下载的 exe）：

```powershell
# 终端 1：起 S 端
.\vsm-server-windows-x86_64.exe

# 终端 2：把视频指到代理，再开验证台
$upstream = "https://commondatastorage.googleapis.com/gtv-videos-bucket/sample/ForBiggerBlazes.mp4"
$env:VSM_POC_VIDEO = "http://127.0.0.1:8080/api/v1/media?url=" + [uri]::EscapeDataString($upstream)
.\vsm-poc-windows-x86_64.exe
```
## 自解压安装包（装调试环境最省事）

`vsm-setup-windows-x86_64.exe` 是 NSIS 打的一键安装包，内含三个 exe 和启动脚本：

- 默认装到 `%LOCALAPPDATA%\VSM`，不需要管理员权限。
- 桌面生成 `VSM` 快捷方式，双击同时拉起 S 端和 C 端。
- 启动脚本 `start-vsm.bat`：先起 `vsm-server.exe`（独立窗口看日志），等 `/healthz` 通过后再起前端。
- 默认前端是正式客户端 `vsm-client.exe`；要起验证台用 `start-vsm.bat vsm-poc.exe`。

打包脚本：`packaging/vsm.nsi`（NSIS）、`packaging/start-vsm.bat`（启动器）。
构建只在 GitHub Actions 上做（`build.yml` 的 `Build installer (NSIS)` 步骤）。
## 中心化浏览器

S 端为每个账号启动一个真实 Chromium（Chrome / Edge，首次调用时自动拉起），进程在 S 端；C 端只拿状态和截图，把点击、输入发回去。

| 环境变量 | 说明 |
|---|---|
| `VSM_CHROME` | 指定浏览器可执行文件；缺省按常见路径找 Chrome / Edge |
| `VSM_BROWSER_HEADED=1` | 有头启动（调试用）；默认 `--headless=new` |
| `VSM_BROWSER_PROXY` | 传给内核的 `--proxy-server` |
| `VSM_DATA_DIR` | 数据目录；账号 profile 在 `<data>/accounts/<id>/profile` |
| `VSM_SERVER_URL` | C 端连的 S 端地址，默认 `http://127.0.0.1:8080` |
| `VSM_ACCOUNT_ID` | C 端用的会话 id，默认 `1`；同 id 的多个 C 端共享同一 S 端会话（同状态同画面，都能操作），不同 id 各看各 |
| `VSM_SCREENCAST_QUALITY` | screencast JPEG 质量，默认 80（视口固定 1240x700，C 端 1:1 显示） |

接口（账号 1 为默认账号，第一次调用自动拉起内核）：

```
POST /api/v1/accounts/{id}/browser/start
POST /api/v1/accounts/{id}/browser/stop
GET  /api/v1/accounts/{id}/browser/state        # {running,url,title,ready,width,height}
GET  /api/v1/accounts/{id}/browser/screenshot   # 按需 PNG（Page.captureScreenshot）
GET  /api/v1/accounts/{id}/browser/frame        # 最新 screencast JPEG（x-frame-seq，高频轮询）
POST /api/v1/accounts/{id}/browser/navigate     # {url}
POST /api/v1/accounts/{id}/browser/back|forward|reload
POST /api/v1/accounts/{id}/browser/click        # {x,y} 视口像素
POST /api/v1/accounts/{id}/browser/right_click  # {x,y} 右键
POST /api/v1/accounts/{id}/browser/wheel        # {x,y,delta_x,delta_y} 滚轮
POST /api/v1/accounts/{id}/browser/type         # {text}
POST /api/v1/accounts/{id}/browser/key          # {key} Enter/Tab/Escape/Backspace/Arrow*
POST /api/v1/accounts/{id}/browser/evaluate     # {expression}
GET  /api/v1/accounts/{id}/browser/history      # 访问历史（Page.getNavigationHistory）
GET  /api/v1/accounts/{id}/browser/bookmarks    # 书签列表
POST /api/v1/accounts/{id}/browser/bookmarks    # {url,title} 加书签（去重，落盘 bookmarks.json）
POST /api/v1/accounts/{id}/browser/bookmarks/remove  # {url} 删书签
```
## 本地

本地只做手动运行验证，不做检查和构建：

```sh
cargo run -p vsm-server                      # S 端，默认 127.0.0.1:8080
cd client && cargo run -p vsm-client         # C 端窗口
cd client && cargo run -p vsm-poc            # 风险点验证台
```

S 端接口：`GET /healthz`、`GET /api/v1/accounts`、`POST /api/v1/intents`、`GET /api/v1/media`。
