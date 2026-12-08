# vcord — Active Memory／Active Focus

[English](README.md)

vcord 的目标：让 agent 在任务执行中持有整体目标、结构、关系与边界：决策时提供当前有效的目标、依据和经验，
行动持续服务整体目标、偏离时推动纠正，并看见真实代价。跨会话只是场景之一。
这个目标是开放的：哪里还没做到，欢迎在 Issues 里告诉我们，也欢迎一起推进。

vcord 把编码 agent 当前的目标、需求、边界、未结义务和证据放在模型上下文窗口之外。
在 agent 做决定的地方把它们交还给 agent，用已记录的验证核对"已完成"的说法，并显示每次检查的代价。

重新开窗时，agent 可以读回已保存的目标、边界和下一步；你也可以查到哪些检查跑过、花了多久、还有哪些待办。

vcord 作为一个本地原生程序运行。agent 通过宿主 hook、三个 MCP 工具或命令行使用它。

## 要解决的问题

长任务里的编码 agent 会反复出现几种模式：

| 模式 | 表现 | vcord 的做法 |
|---|---|---|
| 不计代价求正确 | 全量测试一遍遍重跑，直到会话超时 | 每次已记录的运行后告诉 agent 用了多久；输入没变的检查可以复用，不必重跑 |
| 没有证据的"完成" | "修好了，测试通过"，却没有任何运行记录 | `verify` 运行检查并记录命令、退出码、输出和所属任务；义务凭证据关闭 |
| 遗忘 | 压缩、新窗口或换一个 agent 之后，先前的边界不见了 | 状态存在窗口之外，会话开始时交还，压缩之后也一样 |
| 局部正确、整体偏离 | 每一步都对，工作却偏离了目标 | 目标和边界是显式、有版本的结构；越过边界的编辑在发生前被拦下（Claude Code） |
| 从头再来 | 每次会话重新摸索项目，再问一遍用户已经说过的话 | 稳定的任务 id 和可续接的不可变快照 |

单靠指令很少能改变这些习惯；告诉 agent"最后只跑一次全量"，它仍可能跑十次。vcord 改变的是 agent 看到什么、能做什么。

## 工作方式

- **状态在窗口之外。** 每次保存写出一份不可变快照（*capsule*，以 SHA-256 命名），旁边是只追加的事件日志。当前任务是指向最新 capsule 的受检指针；索引、首屏和报告都从同一份记录重建。
  [会话合同](docs/contracts/session-v1.md) ·
  [检查点格式](docs/contracts/workspace-checkpoint-v3-classified-expiry.md)
- **有预算的首屏。** 会话开始时，agent 在字节预算内拿到目标、下一步、边界、未结义务和约束。放不下的内容会被点名，并给出读取它的确切命令或工具调用。[MCP 服务合同](docs/contracts/mcp-server-v0.md)
- **以用户原话为准。** 需求和边界来自用户说过的话，并保留原文。agent 推断出的内容在用户确认前只是提议；agent 不能自行解除边界。[任务结构](docs/contracts/task-structure-v0.md)
- **有记录的验证。** `verify` 运行声明的检查，保留命令、退出码、输出尾部、时间段和任务。结果绑定到运行时的代码（Git 提交和未提交改动）。
  [验证事件](docs/contracts/verification-events-v1.md) ·
  [本地验证](docs/contracts/local-verification-v1.md)
- **代价可见。** 每条已记录的命令之后，agent 看到它的耗时；会话累计视图变化时也会看到总量。代价只陈述，不用来拦截。[代价回显](docs/contracts/cost-echo-v0.md)
- **交付时报告。** `vcord memory report` 说明这项工作验证了什么、还有什么没结、花了多少。
  [任务报告](docs/contracts/task-report-v0.md)

用 `vcord config report-language en`、`zh` 或 `auto` 设置报告标签的语言。
默认的 `auto` 在聊天中跟随最近一条用户指令，终端报告默认用英文。
`vcord --lang zh memory report` 只让当前终端报告用中文。任务名、进展和引用的证据保留原文。


## 宿主与入口

安装器为它找到的宿主接线。每一部分（指令、hook、MCP）分别配置、分别报告。

| 宿主事件 | vcord 做什么 | Claude Code | Codex |
|---|---|---|---|
| 会话开始 | 给出首屏 | 是 | 是 |
| 用户提问 | 记录用户原话；任务结构变化时交付结构 | 是 | 是 |
| 工具调用前 | 拦下会越过边界的编辑工具 | 是 | 否 |
| 工具调用后 | 记录动作、识别验证、回显代价 | 是 | 是 |
| 压缩前 | 保存续接点 | 是 | 是 |
| 消息显示 | 把 `Cord report:` 行展开为交付报告 | 是 | 否 |
| 停止 | 有未保存的工作时提醒 agent 保存 | 是 | 是 |

表中列的是此版本 vcord 配置的事件；使用前请确认宿主已启用并信任 hooks。

MCP 工具，适用于任何 MCP 宿主：`memory_start`（读当前状态）、`memory_save`（只发变化的部分，其余继承）和 `verify`。命令行读写同一份状态：`vcord start --agent`、`vcord memory save`、`vcord memory details`、`vcord memory report` 等（见 `vcord --help`）。

## 安装

公开安装包按第一个非空的 `LC_ALL`、`LC_MESSAGES`、`LANG` 选择界面语言。中文语系显示中文，其余或未设置时显示英文。macOS 终端关闭语系环境变量时也使用英文。将 TAG 换成发行标签，运行 `sh install.sh TAG --lang zh` 或 `--lang en` 可保存偏好，升级会保留。只改变一次显示可用 `vcord --lang zh doctor`。

要求：Intel 或 Apple Silicon 的 macOS（会识别 Rosetta 终端），安装和管理需要 Python 3，Git 工作区需要 Git。日常使用不需要 Rust 工具链。

首个版本发布前，请按[从源码构建](#从源码构建)一节安装。

版本发布后，在 [Releases 页](https://github.com/fosenai-org/vcord/releases) 选一个版本，运行它给出的安装命令。命令形式如下，其中 `TAG` 换成该版本号：

```text
curl -fsSL https://github.com/fosenai-org/vcord/releases/download/TAG/install.sh | sh -s -- TAG
```

安装器挑选适合你这台 Mac 的包，在运行任何东西之前核对它的摘要、文件清单和两个原生二进制；任何一项不符就停下，不动已有安装。新安装放在 `~/.vcord`；已有的 `~/.cord-plg` 安装留在原处。`cord-plg` 仍是同一命令的兼容名。

```sh
vcord status
vcord doctor
```

在安装器自己拥有的安装上再次运行安装器，就地升级：任务状态（检查点、会话、账本）原样保留，旧文件备份在安装目录旁边。不属于安装器的安装会被拒绝。

**卸载。** `vcord uninstall` 删除整个安装目录（包括全部任务状态）以及安装器写入的宿主条目。想保留状态，先把安装目录复制到别处。

细节，包括每项检查能证明和不能证明什么：
[安装说明](docs/standalone-install.md) 和
[分发](docs/distribution.md)（英文）。

### 从源码构建

```sh
scripts/make-private-pack.sh --out ../vcord-pack
../vcord-pack/install
```

`--out` 必须是尚不存在的目录。包里的安装器按上文同样的规则选择安装目录。构建需要 Python 3 和 Rust 1.95.0；依赖取到后，可以按 `Cargo.lock` 离线构建，见 [分发](docs/distribution.md)。在这份源码的副本上运行公开检查，见 [公开源码](docs/public-source.md)。

## 术语

| 术语 | 含义 |
|---|---|
| capsule | 任务的不可变快照：目标、约束、未结义务、证据、下一步。以 SHA-256 命名，并链接到上一份 |
| basis | 结果被观察时的状态：Git 提交、未提交改动或数据集摘要 |
| 未结义务（open obligation） | 任务还欠着的事。不会被悄悄丢掉；关闭需要证据 |
| 边界（boundary） | 用户设定的限制，例如"不要改 tests/"。只有用户自己的话能解除 |
| 首屏（first screen） | agent 在会话开始时读到的内容，有字节预算；放不下的会被点名并给出读取方法 |
| `verify` | 由 vcord 运行并留下记录的检查，让"测试通过"指向一次真实的运行 |

## 已知限制

- **效果尚未确立。** 上述机制约束的是声明过的路径，不能拦住宿主里每个错误选择或任意 shell 命令。我们已在有限情境中比较过有无 vcord 的结果；现有证据仍不足以判定它能普遍减少遗忘、错报完成或总成本。
- **shell 写入只观察，不拦截。** 边界在编辑前拦下编辑工具；通过 shell 命令写入的文件在事后记录。Codex 没有编辑前 hook，所以在那里没有任何东西会在编辑前被拦下。
- **不同入口的首屏可能不同。** 对同一个保存点，命令行和 hook 显示的义务可能与 MCP 首屏不同。每个首屏都会显示或点名每一项义务；要看全部，读当前入口 `Omitted` 提示点名的内容。
- **`memory stats` 只计数，不衡量节省。** 它报告会话数、首屏大小、有效性和关闭数。节省的时间或 token 需要同一任务有无 vcord 的成对运行。
- **只提供 macOS 包。** 一行安装器只服务 macOS。其他系统可以从源码构建，发行检查不覆盖它们。

## 许可

Apache License 2.0，见 [LICENSE](LICENSE) 和 [NOTICE](NOTICE)。第三方组件保留各自的许可，列在 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。
