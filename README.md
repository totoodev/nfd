# @totoodev/nfd

原生系统文件对话框(Node.js / Bun):**Windows / macOS / Linux**,基于
[napi-rs](https://napi.rs) + [rfd](https://github.com/PolyMeilex/rfd)。

四个接口,取消一律返回 `null`:

| 接口 | 说明 | 返回 |
| --- | --- | --- |
| `pickFolder(options?)` | 选择文件夹 | `Promise<string \| null>` |
| `pickFile(options?)` | 选择单个文件 | `Promise<string \| null>` |
| `pickFiles(options?)` | 多选文件 | `Promise<string[] \| null>` |
| `saveFile(options?)` | 保存文件 | `Promise<string \| null>` |

## 安装

```bash
npm install @totoodev/nfd    # 或 bun add @totoodev/nfd
```

预编译二进制按平台拆分在可选依赖里(`@totoodev/nfd-darwin-arm64` 等),
安装时自动选择,无需本地编译。支持 x64 与 arm64(Node.js >= 14,Bun)。

## 快速开始

```js
import { pickFile, pickFiles, pickFolder, saveFile } from "@totoodev/nfd";

// 选择文件(带过滤器);取消返回 null
const file = await pickFile({
  title: "选择一张图片",
  filters: [
    { name: "Images", extensions: ["png", "jpg", "jpeg"] },
    { name: "All files", extensions: ["*"] },
  ],
});
if (file === null) {
  console.log("用户取消了");
}

// 多选
const files = await pickFiles({ filters: [{ name: "Text", extensions: ["txt", "md"] }] });

// 选择文件夹
const dir = await pickFolder({ defaultPath: process.env.HOME });

// 保存文件(预填文件名)
const target = await saveFile({ defaultName: "untitled.txt", filters: [{ name: "Text", extensions: ["txt"] }] });
```

TypeScript 类型开箱即用:

```ts
import { pickFile, type DialogOptions, type FileFilter } from "@totoodev/nfd";

const filters: FileFilter[] = [{ name: "Images", extensions: ["png", "jpg"] }];
const options: DialogOptions = { title: "Pick an image", filters };
const file: string | null = await pickFile(options);
```

## API

### `pickFolder(options?: DialogOptions): Promise<string | null>`

打开"选择文件夹"对话框。`filters` 字段被忽略。

### `pickFile(options?: DialogOptions): Promise<string | null>`

打开"打开文件"对话框,单选。

### `pickFiles(options?: DialogOptions): Promise<string[] | null>`

打开"打开文件"对话框,多选。取消返回 `null`(不是空数组)。

### `saveFile(options?: SaveDialogOptions): Promise<string | null>`

打开"保存文件"对话框。

### 选项

```ts
interface FileFilter {
  /** 过滤器显示名,如 "Images" */
  name: string;
  /** 扩展名(不带点),如 ["png", "jpg"];"*" 匹配所有文件 */
  extensions: string[];
}

interface DialogOptions {
  /** 对话框标题(缺省用系统默认) */
  title?: string;
  /** 初始目录 */
  defaultPath?: string;
  /** 文件类型过滤器;pickFolder 忽略 */
  filters?: FileFilter[];
}

interface SaveDialogOptions extends DialogOptions {
  /** 预填文件名,如 "report.pdf" */
  defaultName?: string;
}
```

说明:

- 过滤器扩展名带不带前导点都可以(`"png"` / `".png"` 等价,内部会去掉点);
  `"*"` 表示所有文件。
- 非法选项(空 `name`、空扩展名、空白路径等)**同步抛出** `Error`,
  在打开对话框之前失败,方便尽早暴露调用错误。
- 对话框内部错误(如 macOS 上从 worker 线程调用)使 Promise **reject**。

## 线程模型

`rfd` 是阻塞 API;本包保证**调用本身立即返回 Promise**,不卡 JS 事件循环:

- **Windows / Linux** —— 阻塞调用跑在本包自有的 **tokio 后台线程**
  (`spawn_blocking`,独立 runtime,线程名 `nfd`)上;对话框开着的时候
  JS 事件循环完全可用(timers、IO 照常)。
- **macOS** —— AppKit 只允许主线程弹对话框;`rfd` 在非 `NSApplication`
  进程(Node / Bun)里从其它线程调用会直接 panic
  (`"You are running RFD in NonWindowed environment"`)。因此 macOS 上对话框
  在任务的 `resolve` 阶段运行,即 **JS 主线程**:`Promise` 依旧立即返回,
  事件循环仅在模态面板打开期间暂停(与 Electron 同步对话框一致),面板
  关闭后自动恢复。面板关闭后本包会短暂排空主 run loop,让面板的关闭动画
  与窗口销毁真正完成——否则面板会在对话框原位留下一个隐形窗口,鼠标移入
  该区域会一直显示旋转光标(Node/Bun 之后不会再驱动 AppKit 事件循环)。

由此,macOS 还有一个限制:**请在主 JS 线程调用本包**(worker_threads 里
调用会 reject);Windows / Linux 无此限制。

并发调用多个对话框是允许的(Windows / Linux 上会并排弹出;macOS 上按
`resolve` 顺序先后弹出),但交互上建议一次只开一个。

Windows 上对话框打开期间会被持续置顶(相当于 macOS 的面板层级):
Node/Bun 进程没有前台窗口,不置顶的话对话框经常弹在其他窗口后面。

## 平台实现

| 平台 | 后端 | 备注 |
| --- | --- | --- |
| Windows | Win32 `IFileDialog` 通用对话框(COM) | **对话框强制置顶**(`HWND_TOPMOST`),不会弹在其他窗口后面 |
| macOS | AppKit `NSOpenPanel` / `NSSavePanel` | 主线程运行(见上);面板固定在最顶层 |
| Linux | XDG Desktop Portal(D-Bus) | 无 portal 时自动降级 zenity;纯 Rust 依赖,**预编译产物不依赖 GTK** |

## Linux 运行要求

预编译产物(实测 `nfd.linux-x64-gnu`)的完整要求:

**加载(`require` 成功):**

- **glibc ≥ 2.17** —— 二进制最高只用到 `GLIBC_2.17` 符号,仅链接
  `libc / libm / libpthread / libdl`,无 GTK / libwayland / libdbus 等系统库。
  信创 Kylin V10 / UOS V20(glibc 2.28)可直接加载。
- **glibc 版 Node.js ≥ 14**(或 Bun)。**musl 系统(Alpine 等)暂不提供预编译包**。
- x64 与 arm64 均有;npm 安装时自动选择对应平台包。

**弹出对话框:**

- 图形会话(X11 或 Wayland,即 `DISPLAY` / `WAYLAND_DISPLAY` 有效)。
- D-Bus 会话总线(`DBUS_SESSION_BUS_ADDRESS`,桌面登录会话自带)。
- **xdg-desktop-portal 与 zenity 至少安装一个**:
  - `xdg-desktop-portal`(推荐,Kylin/UOS 上安装 `xdg-desktop-portal` +
    对应桌面后端如 `xdg-desktop-portal-gtk`);
  - 或 `zenity`(`yum/apt install zenity`)作为降级方案。

缺后端时对话框无法显示:从 v0.1.1 起 Promise 会 **reject 并给出具体原因**
(如 `nfd: the native dialog failed: ...`),不再像旧版那样静默返回 `null`
被误认为"用户取消"。

快速体检(在目标机器上执行):

```bash
node -v && ldd --version | head -1          # Node 与 glibc 版本
which zenity; systemctl --user status xdg-desktop-portal 2>&1 | head -3
echo "DISPLAY=$DISPLAY DBUS=$DBUS_SESSION_BUS_ADDRESS"
node -e "require('@totoodev/nfd').pickFile().then(console.log).catch(console.error)"
```

## 示例

```bash
node example/demo.mjs            # 交互式菜单
node example/demo.mjs pickFile   # 直接打开某一个对话框
bun example/demo.mjs saveFile    # 同样适用于 Bun
```

TypeScript 示例见 [example/demo.ts](example/demo.ts),`npm run typecheck` 校验。

## 开发

```bash
npm install
npm run build        # release 构建当前平台(napi build --platform --release)
npm run build:debug  # 调试构建
npm test             # 冒烟测试(Node);npm run test:bun 用 Bun 跑同一份
npm run typecheck    # tsc --noEmit
npm run build:local  # 尽可能多的交叉目标(scripts/build-local.mjs)
```

仓库布局是标准 napi-rs 单包结构:`src/lib.rs` 是 Rust 绑定,
`index.js` / `index.d.ts` 由 `napi build` 自动生成并提交,
`npm/<platform>/` 是各平台二进制包(由 `napi create-npm-dirs` 生成)。

冒烟测试**不会弹对话框**(CI 是无头环境),只验证加载、导出形状和参数校验。

## 发布

1. 改 `package.json` / `Cargo.toml` 版本,提交;
2. 打 tag:`git tag v0.1.0 && git push --tags`;
3. CI(`.github/workflows/build.yml`)构建 6 个目标、跑冒烟测试,
   然后把平台包 + 主包发布到 npm。

首次发布需要仓库 secret `NPM_TOKEN`(新包还不能用 Trusted Publishing);
之后可以删掉 secret,改用 npm OIDC Trusted Publishing 自动认证。

## License

MIT
