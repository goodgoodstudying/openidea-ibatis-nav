# iBATIS Navigator

OpenIDEA 插件：在 iBATIS 2.x 项目里，让 Java 代码中的语句 key 和 `sqlMap` XML 互相跳转 —— 行为对齐 JetBrains 的 MyBatis 插件。

```java
dao.queryAll("UserMapper.queryById", map);
//            └─ Ctrl+Click ──▶ UserMapper.xml
//                              <select id="queryById" parameterClass="java.util.HashMap">
```

反向同样可用：在 `queryById` 上 Ctrl+Click，列出全项目所有调用点（多处调用时弹出候选列表）。

## 功能

| 能力 | 说明 |
| :--- | :--- |
| Java → XML | 光标在 `"命名空间.语句id"` 字面量上 Ctrl+Click，跳到对应 XML 的 `id` 属性值 |
| XML → Java | 光标在语句 `id` 上 Ctrl+Click，列出全项目调用点 |
| `resultMap` 引用 | `resultMap="x"` / `resultMap="命名空间.x"` → 对应的 `resultMap id` |
| 补全 | Java 里敲到 `"UserMapper.` 之后，提示该 sqlMap 的语句 id，接受后替换整个字面量 |
| Gutter 箭头 | Java 侧每个可解析的 key 一个箭头指向 XML；XML 侧每条语句一个箭头指向第一个调用点 |
| 悬停看 SQL | 光标停在 key 或 XML 语句 id 上，显示标签类型、`parameterClass`/`resultClass`/`resultMap` 和语句正文 |
| 拼写检查 | 命名空间存在但语句 id 不存在时标黄（命名空间本身找不到时保持安静，避免误报） |
| 拼接字面量 | `"UserMapper." + "queryById"` 这种跨行拼接也能识别 |
| 复制语句名 | 命令 **iBATIS Navigator: Copy Statement Reference**，把光标的 `命名空间.语句id` 复制到剪贴板 |

- 语句标签：`select`、`insert`、`update`、`delete`、`statement`、`procedure`
- 命名空间：`<sqlMap namespace="…">`，同时兼容 MyBatis 风格的 `<mapper namespace="…">`
- 属性值单双引号都支持

## 安装

插件包就是这个仓库目录本身：`plugin.toml` + `dist/plugin.wasm`。

OpenIDEA 里任选一种：

- **Settings › Plugins › Install Plugin from Package File…** → 选仓库里的 `plugin.toml`（也可先压成 zip 选 zip）
- **Settings › Plugins › Install Plugin from Disk…** → 选本仓库目录

安装时授予三项能力：`project.read`（读工程文件，定位 XML 和调用点）、`editor.read`（复制语句名时读取光标位置）、`clipboard`（写入剪贴板）。仓库自带的 `dist/plugin.wasm` 是可直接安装的构建产物，不装 Rust 也能用。

## 兼容性

针对 **OpenIDEA 0.1.58**（插件 API `1.21`）构建。其他版本若插件 API 有变动：

1. 把 `vendor/openidea-plugin` 换成对应 tag 的 SDK（`https://github.com/l0ng-ai/openidea/tree/vX.Y.Z/sdk/rust/openidea-plugin`）
2. 同步 `plugin.toml` 的 `engines.openidea`

## 实现说明

插件是 **WebAssembly 组件**（OpenIDEA 插件模型），不是 IntelliJ 平台 JAR。用到五个 provider：`definition`、`line-markers`、`completion`、`hover`、`diagnostics`，外加一个命令 `copy-reference`，都声明在 `plugin.toml` 里，语言为 `java` 和 `xml`。

两个方向走的是完全不同的数据源，这一点决定了实现：

- **Java → XML**：`find_files("**/UserMapper.xml")` + `read_file`，走 IDE 工程索引，毫秒级。找不到时退化为全项目搜 `namespace="UserMapper"`，兼容命名空间与文件名不一致的工程。
- **XML → Java**：XML 里没有"调用者"，只能全项目文本搜索 `"UserMapper.` 前缀。

后者有个坑：编辑器 provider 只有 **50ms 软预算 / 500ms 硬中断**，全项目搜索通常要 100ms 上下，结果会被宿主丢弃。所以不按语句逐条搜，而是：

1. 打开 XML 时（宿主调 `line_markers`）**按命名空间一次搜完**所有 `"namespace.` 命中，整批写进缓存；这次结果可能被丢，但缓存留下了。
2. 真正 Ctrl+Click 时是纯内存命中，无搜索。
3. 缓存以 `project.generation()` 为代次键，工程文件一改整体失效，不会读到脏数据。

解析都是手写的轻量扫描（没有引第三方 XML/Java 解析器）：XML 只取导航需要的属性及其坐标，Java 侧跳过注释、字符字面量和文本块，只认 `标识符.标识符` 形状的字符串，路径、类名、URL 之类不会被误判。

## 构建

需要 Rust 1.85+（`edition = "2024"`）和 `wasm32-wasip2` 目标：

```bash
rustup target add wasm32-wasip2
cargo test                                          # 单元测试
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/openidea_plugin_ibatis_nav.wasm dist/plugin.wasm
```

Windows 上没有 Visual Studio（MSVC 链接器）时，宿主侧的 build script / 测试需要 GNU 工具链配合 Rust 自带的 `rust-lld` 自包含链接，仓库里的 `.cargo/config.toml` 已经配好，用 `cargo +stable-x86_64-pc-windows-gnu ...` 即可；wasm 产物不受影响。

SDK 以 `vendor/openidea-plugin` 内联在仓库里（Apache-2.0），拉下来就能离线构建，不需要联网拉 SDK。

## 目录

```
plugin.toml              插件清单
icon.svg                 市场图标
dist/plugin.wasm         构建产物（可直接安装）
src/lib.rs               provider 实现、缓存与预热
src/sqlmap.rs            sqlMap XML 解析
src/java.rs              Java 字符串字面量扫描
src/text.rs              编辑器坐标/字节偏移互转
vendor/openidea-plugin/  OpenIDEA 插件 SDK（内联）
```

## 发布新版本

插件通过社区登记仓库 [l0ng-ai/openidea-plugins](https://github.com/l0ng-ai/openidea-plugins) 上架，发一版走这五步：

1. **改代码并涨版本**：`plugin.toml` 的 `version`、`change-notes` 和 `Cargo.toml` 的 `version` 一起改。
   包名是 `<id>-<version>.oiplugin`，登记条目也按版本 + sha256 固定，所以版本号必须变。
2. **构建并推送**：
   ```bash
   cargo +stable-x86_64-pc-windows-gnu test
   cargo +stable-x86_64-pc-windows-gnu build --release --target wasm32-wasip2
   cp target/wasm32-wasip2/release/openidea_plugin_ibatis_nav.wasm dist/plugin.wasm
   git commit -am "feat: 0.2.5 …" && git push
   ```
3. **跑签名发布工作流**：Actions › `publish` › Run workflow › mode 选 `pack`。
   它用仓库 secret `PUBLISHER_KEY_B64` 签名、跑 `openidea-plugin check`、建 `v<version>` Release 并挂上 `.oiplugin`。
   （Windows 本机编不出这个 CLI，所以签名放在 Ubuntu runner 上做。）
4. **更新登记条目**：在 `l0ng-ai/openidea-plugins` 的 fork 里给
   `plugins/goodgoodstudying.ibatis-nav.toml` 追加一个 `[[versions]]`：
   ```toml
   [[versions]]
   version = "0.2.5"
   package = "https://github.com/goodgoodstudying/openidea-ibatis-nav/releases/download/v0.2.5/goodgoodstudying.ibatis-nav-0.2.5.oiplugin"
   sha256 = "<Release 里显示的 sha256>"
   ```
   然后 push、开 PR。旧版本条目按需要保留：每个版本记录它所需的插件 API，IDE 会安装自己能加载的最新一个。
5. **等合并**：CI 会重新校验 sha256、`check` 和签名；合并后一小时内进入内置索引。
   IDE 里 **设置 › 插件 › 齿轮菜单 › 重新扫描插件** 可以立即拉到。

只有首次上架需要新增 `publishers/goodgoodstudying.toml`；后续版本只改 `plugins/` 下的条目。
更换签名密钥时要先让旧钥给新钥背书（`openidea-plugin endorse`），否则已安装用户更新时会看到签名者变更提示。

## 已知限制

- 只认单个字符串字面量；`"UserMapper" + ".query"` 这类拼接不解析。
- 没有实现 Find Usages / Rename（`definition` 已能列出全部调用点）。
- 反向跳转依赖文本搜索，注释掉的旧代码里同名字面量也会出现在结果里。
- 一个命名空间对应多份 sqlMap（多模块同名 namespace）时，跳转和补全会覆盖全部文件；诊断在"多份都不含该 id"时保持安静，避免误报。
- 插件实例被回收（闲置 5 分钟）后再首次点击 XML，需要重新预热，可能第一次点击无响应、第二次正常。

## License

Apache-2.0。`vendor/openidea-plugin` 来自 [l0ng-ai/openidea](https://github.com/l0ng-ai/openidea)，同样为 Apache-2.0，其许可证见该目录下的 `LICENSE`。
