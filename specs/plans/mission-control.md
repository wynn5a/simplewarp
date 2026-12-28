# 工作计划：Mission Control

## 目标

同时跑几个 agent 时，用户在一个地方就能看到谁在等自己、谁失败了、谁做完了，并能就地处理。

形态：窗口顶栏有一个常驻按钮，点击后在顶栏下方展开成一整页；再点一次、按 Esc 或切换标签页就收起。
点 agent 通知直接打开对应的标签页，不经过这一页。

设计稿：<https://claude.ai/artifact/2woygPKeSkHsg7jtoVBvMY>（私有）。

## 非目标（v1）

- 不派任务，不建 worktree。
- 不主动给出收尾动作：完成的卡片上没有合并、清理、建 PR 之类的建议。
- 不改 `ProgramStatusModel`、`CLIAgentSessionsModel` 的状态语义。
- 不显示已关闭标签页里的会话。卡片本身不持久化，重启后由恢复出来的会话重新得出。

## 产品规则

### 顶部按钮

- 每个窗口都有，位置固定在顶栏右侧，横排和竖排标签都一样。不能从工具栏配置里移除。
- 数字 = 等你的 + 失败的。为 0 时只显示图标。运行中和已完成都不计数。
- 数字统计所有窗口。tooltip 写明各类数量和快捷键。
- 快捷键 ⌘⇧U（其他平台 Ctrl+Shift+U），命令面板里也有同名命令。落地前再确认一次没有冲突。

### 页面

| 列 | 内容 | 顺序 |
|---|---|---|
| Needs you | 等你、失败 | 等你在前，失败在后；同类中等得最久的在前 |
| Working | 运行中、自动重试中 | 开始得最早的在前 |
| Finished | 已完成、在等下一句输入（看过也保留） | 最新的在前 |

- 一个终端最多一张卡片。
- 页面盖住顶栏以下的全部区域，包括竖排标签栏和侧边面板。终端继续运行，尺寸不变。
- 以下操作会收起页面：Esc、再点按钮、切换标签页、新建标签页、聚焦某个 pane。收起后焦点回到原来的 pane。
- 收起后不记住状态，重启后总是收起的。
- 顶栏可能被隐藏（全屏、悬停显示），所以页面自带 Close 按钮。

### 卡片上的按钮

| 来源 | 等你 | 失败 | 运行中 | 完成 |
|---|---|---|---|---|
| SimpleWarp agent | Approve、Deny、Open tab | Retry、Open tab | Open tab | Open tab、Clear |
| 有插件的 CLI agent | Open tab | Open tab | Open tab | Open tab、Clear |
| 支持 OSC 7501 的程序 | Open tab | Open tab | Open tab | Open tab、Clear |
| 其他 CLI agent | — | — | Open tab | — |

做不到的操作不显示按钮。

CLI agent 在 v1 不能就地批准或回复。目前没有把批准结果送回 CLI 的通道，只能往 PTY 写按键，
而权限提示和提问大多是选择菜单，写入的文字加回车可能选中一个用户没看到的选项。见阶段 3。

### 通知

- 点 agent 通知（SimpleWarp agent、CLI agent、OSC 7501）：把窗口带到前面，打开对应终端所在的标签页。
  终端已经关闭时只把窗口带到前面。
- 应用内的 agent toast 点击后行为相同。
- 命令跑完、等密码、程序自己发的 OSC 9/777 通知：仍然跳到原来的 pane。
- 页面在当前活动窗口展开时，不再弹 agent toast。

### 卡片何时消失

- 完成的卡片：重新开始运行，或点了 Clear。只是看过不会消失。
- 失败的卡片：重新开始运行，或用户在那个 pane 里继续操作。
- 任何卡片：对应终端关闭，或会话结束。

## 现状

| 需要的东西 | 已有 | 位置 |
|---|---|---|
| SimpleWarp agent 状态 | `ConversationStatus`、`UpdatedConversationStatus` | `app/src/ai/agent/conversation.rs`、`app/src/ai/blocklist/history_model.rs` |
| CLI agent 状态 | `CLIAgentSessionsModel`，按 terminal view id 索引 | `app/src/terminal/cli_agent_sessions/mod.rs` |
| 程序状态 | `ProgramStatusModel` | `app/src/terminal/program_status/mod.rs` |
| 跳到某个终端 | `WorkspaceAction::FocusTerminalViewInWorkspace`，含跨窗口 | `app/src/workspace/action.rs` |
| 所有窗口的 workspace | `WorkspaceRegistry::all_workspaces` | `app/src/workspace` |
| 桌面通知 | `NotificationContext::BlockOrigin`，是唯一的一种来源 | `app/src/notification.rs`、`app/src/lib.rs`、`root_view.rs` |
| 停用的工具栏项 | `HeaderToolbarItemKind::AgentManagement` | `app/src/workspace/header_toolbar_item.rs` |

`AgentManagement` 这个位置不复用：它属于可配置工具栏，用户能移除，已存的配置里也可能没有它。
按钮改放在 `add_configurable_right_side_tab_bar_controls` 里不可配置的那一段，头像按钮之前。

## 设计

### 不放进 `tabs`

`Workspace::tabs` 里每一项都必须有 `PaneGroup`，`active_tab_index` 又被持久化、⌘1–9、拖拽、分组、
撤销关闭等多处使用。页面因此是 workspace 上的一个独立状态，不占标签位。

`Workspace` 新增两个字段：`mission_control_view: ViewHandle<MissionControlView>` 和
`is_mission_control_open: bool`。`render` 在打开时用页面替换 `panels_row`，顶栏和其他浮层照常渲染。

收起的入口集中在两处：`set_active_tab_index` 和 `focus_pane`。`focus_pane` 可能落在当前标签页，
所以不能只靠索引变化判断。启动和恢复窗口时也会调用 `set_active_tab_index`，此时本来就是收起的，没有影响。

打开时顶栏不显示"当前标签"的高亮。点当前标签也要能收起，因此不能因为索引相同就提前返回。

### `MissionControlModel`

新增 singleton，位于 `app/src/mission_control/`：

```text
mod.rs        MissionControlModel：订阅三个来源，产出卡片列表
card.rs       Card、CardState、CardSource，纯数据
merge.rs      归并、排序、计数，纯函数，可单测
view.rs       MissionControlView
```

- 卡片以 terminal view id 为键。模型自己只存三样东西：进入当前状态的时间、已清除的标记、
  上次的状态。其他内容都从来源读取，不复制。
- 归并优先级：SimpleWarp agent 会话正在运行、等你或失败时用它；否则用有插件的 CLI agent 会话；
  否则用程序状态；最后是只能识别出命令的 CLI agent。
- 排除 `should_exclude_from_navigation()` 的会话。
- `all_live_conversations()` 会带上已关闭的终端，所以要和 `WorkspaceRegistry` 里现存的终端求交集。
- `Cancelled` 不产生卡片。`TransientError` 归入运行中。
- 恢复出来的会话（`ConversationStatusUpdate::Restored`）已完成、且终端正停在这个会话里时，产生 Finished
  卡片，时间取会话最后一次运行的时间。恢复出来的失败不产生卡片。
- "已清除"绑定到那一次状态变化；同一终端下次完成时重新出现。
- 只有卡片列表真的变了才发 `Changed` 事件。流式输出期间不触发重绘。

归并时不锁 `TerminalModel`。

### 就地处理

模型不执行操作，由页面发 `WorkspaceAction`，再转到对应的 `TerminalView`。

- **Approve**：卡片记下 `AIAgentActionId`。执行前核对待处理动作的 id 仍与卡片一致，不一致就什么都不做，
  刷新卡片。必须走 `AIBlock` 现有的接受路径：改文件由 diff view 的 `try_accept_action` 执行，
  命令要先取编辑器里的文本，直接调用 `execute_action` 会丢掉这些。
- **Deny**：`cancel_action_with_id(…, CancellationReason::ManuallyCancelled)`，同样先核对 id。
- **Retry**：`TerminalView::handle_resume_conversation`。
- 卡片必须显示完整的待批准内容。命令全文可滚动查看，不截断；改文件时列出文件名，
  内容放不下的动作不给 Approve，只留 Open tab。
- `get_pending_action` 只看当前会话，需要补一个按会话 id 查询的公开方法。

### 通知

`NotificationContext` 增加 `Agent { window_id, terminal_view_id }`。`Event::SendNotification` 要带上
通知类别：由 `send_agent_desktop_notification_or_show_banner` 发出的是 agent 类，其余保持 `BlockOrigin`。
`lib.rs` 里的点击处理改成穷尽匹配，新增 `root_view:focus_terminal_view` 动作。

何时发通知的现有条件不变。

### 安全与隐私

- 程序状态、CLI 摘要和命令文本都是不可信内容：按纯文本渲染，限制长度，不写日志，`Debug` 不输出。
- 不新增网络请求，不新增持久化。

## 阶段

阶段 1、2 一起实现、一起交付，所以不加 feature flag。

1. **看得到。** 模型、归并、顶部按钮、页面、Open tab、Clear、快捷键和命令面板。
2. **处理得了。** Approve、Deny、Retry，通知和 toast 改道。
3. **CLI agent 就地回复（先验证）。** 逐个 agent 验证：agent 停在普通输入提示时写入文字是否可靠；
   权限提示能否经插件的 hook 返回结果。要先区分"权限"和"提问"，现在两者都是 `Blocked { message }`。
   验证不过就维持 Open tab。
4. **v2。** 派任务、worktree。另写规格。

## 测试

单元测试（`merge_tests.rs`、`mod_tests.rs`）：

- 归并优先级：同一终端有多个来源时只出一张卡片。
- 计数只含等你和失败。
- 三列的排序。
- 清除后同一次完成不再出现，下一次完成会出现。
- 恢复的已完成会话只在终端停在其中时有卡片；关闭终端后卡片消失。
- 待批准动作的 id 变了，Approve 不执行任何动作。
- 旧格式的 `BlockOrigin` 通知数据仍能解析。

Workspace 测试（`view_tests.rs`）：

- 展开后切换标签、点当前标签、新建标签、聚焦 pane 都会收起。
- 展开和收起不改变 `tabs`、`active_tab_index`、窗口快照。
- 展开时关闭最后一个标签页，窗口照常关闭。

集成测试（`crates/integration`）：用 OSC 7501 序列让一个后台标签进入 `blocked`，检查按钮数字，
打开页面，点 Open tab，确认落在那个标签。

人工验证：横排和竖排标签、浅色主题、窄窗口、隐藏顶栏的全屏、两个窗口、点击真实的 macOS 通知。

## 风险

| 风险 | 处理 |
|---|---|
| 批准了一个已经换掉的动作 | 批准前核对动作 id |
| 页面展开时按键仍进入终端 | 打开时把焦点移到页面；测试里输入文字，确认 PTY 没收到 |
| 依赖当前 pane 的快捷键在页面展开时误触发 | 页面有自己的 keymap context，逐个检查会改动 pane 的 workspace 快捷键 |
| 没装插件的 CLI agent 看不出在等你 | 卡片只写 Running，不猜测状态 |
| 状态事件频繁导致重绘 | 列表不变就不发事件 |

## 随实现更新

`app/SPEC.md` 的职责里加上 Mission Control；各阶段的结果记在本文件末尾。

## 结果

### 阶段 1、2（2026-12-24）

按钮、页面、卡片动作和通知改道都已实现。实现中定下的细节：

- 卡片上的命令如果在终端里被改过，Approve 不执行，改为跳到那个标签让用户确认。
- 命令或 MCP 调用含隐藏字符、超过 20,000 字符，或 MCP 服务器未知时，不提供 Approve。
- 只有 OSC 9;4 进度的程序不出卡片；恢复出来的失败和恢复出来的完成一样不出卡片。
- 用户在失败的终端里运行命令后，那张失败卡片消失。
- 页面展开时，关闭面板、关闭标签一类快捷键只收起页面。
- 通知高亮和 ↑/↓ 选中共用一个强调色边框。
- 页面宽度小于 840px 时三列改为上下排列。

真机截图核对过：深色横排标签、浅色竖排标签、空状态、窄窗口、键盘选中后的滚动。截图里的卡片是
预置数据，不是真实 agent 产生的。集成测试覆盖 OSC 7501 从后台标签到 Open tab 的全程。

还没验证：点击真实的 macOS 通知、真实 agent 请求的 Approve 和 Retry、两个窗口、隐藏顶栏的全屏、
quake 模式、真正关闭最后一个标签。

### 调整（2026-12-28）

- 完成的卡片以前看过一眼就消失，重启后恢复的会话也没有卡片，结果标签上打着勾、页面里却找不到。
  现在一直保留到重新运行或点 Clear。重启后，清除过的已完成会话会再次出现。
- agent 通知和应用内 toast 点击后直接打开标签页。`OpenMissionControl` 动作和打开时的高亮随之删除。
