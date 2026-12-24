# P6 规格：压缩移植的修复

对照 pi 0.73.1 审查 P2 / P5 的压缩后，修复四个问题。切点、摘要 prompt、增量更新、文件清单和回放不变。

| 问题 | 原来 | 现在 |
| --- | --- | --- |
| 自定义端点的窗口 | 一律按 128k | 用户填写的值 > 按模型名查到的值 > 128k |
| 超窗识别 | 只认 400 和少数几种文案 | 补上智谱 / z.ai 的错误码 `1261`、`model_context_window_exceeded`、pi 的各家文案，以及 413、422；限流类文案先排除 |
| 换到小窗口模型 | 摘要请求只受会话用量的 3/4 约束 | 同时受写摘要的模型的窗口约束；最紧一档仍超出时截掉中段 |
| 输出达到上限的提示 | "Input exceeded context window limit." | 说明回复达到了模型的输出上限 |

## 设计

- **窗口表**：`local_inference::context_window` 增加常经自定义端点使用的模型，各家不同时取较低值。
  `custom_model_window` 忽略大小写和厂商前缀（`zai-org/GLM-5-FP8`）。
- **手动填写**：Settings 的自定义端点弹窗，每个模型多一列 Context window，接受 `200000`、`200k`、`1M`，
  范围 4,000 到 10,000,000；留空为自动。存进 `CustomEndpointModel.context_window`，旧数据照常读取。
  执行配置的 `context_window_limit` 仍然只能调低。
- **摘要请求的上限**：`（窗口 − 摘要输出上限）的 4/5`，留 1/5 给估算误差。窗口经
  `SummarizeConversation.context_window = 5` 传入，0 表示未知。

## 与 pi 的差异

- 400 且正文为空时不当作超窗（pi 会）：无法与其他错误请求区分，误判会多做一次有损压缩。
- 不识别静默超窗和截断式超窗（pi 按用量判断）。前者由每次请求前的阈值检查覆盖。

## 验证

`crates/local_inference/tests/live_provider.rs` 的 `an_overflowed_conversation_goes_on_after_a_compaction`
和 `a_summary_for_a_smaller_model_fits_its_window`，用真实端点运行。结果见 `simplify-specs/plan.md`。
