# 排查桌面会话耗时

在会话顶部打开「轨迹」，展开「模型请求」查看每次 HTTP 尝试。导出的 JSONL 包含原始对话、工具参数和结果，分享前请脱敏。

## 计时口径

- 每个用户回合从 `round=1` 开始。按事件顺序从 `round_start` 读到下一个 `round_start`，同一轮可能有压缩和上下文溢出后的多次模型请求。
- `round_model.round_elapsed_ms` 是从本轮开始到模型请求结束的累计时间。准备阶段包含输入保存。压缩阶段包含 `purpose=compact` 的模型请求。工具轮以 `round_tools.round_elapsed_ms` 为准，包含前面的模型阶段、工具、结果折叠和会话保存。并行工具看 `tools_ms`，逐项相加会重复计算。轮后 Stop 钩子和任务收尾另计。
- `request.duration_ms` 覆盖所有尝试和退避。`ttft_ms` 沿用首个 SSE 字节口径，心跳也算。两者和 `first_output_ms` 均从逻辑请求开始计时，首包与首输出取最后一次尝试。首输出指可见文本、非空推理片段或工具调用开始。缺失表示没观察到对应事件。
- `attempts[].start_ms` 是相对逻辑请求开始的偏移。响应头、首包、首输出和单次耗时均从本次发送起算。`backoff_ms` 为发送失败后的实际睡眠，独立于单次耗时。`max_chunk_gap_ms` 为相邻 SSE 数据块的最大间隔。
- `request_bytes` 与 `wire_bytes` 分别是 JSON 和可选压缩后的正文长度，不含 HTTP 头。`provider_inflight` 是发送时当前进程同名供应商的在途请求数，含本次。无法直接看到服务端队列或其他进程的请求。
- `cache_hit_ratio` 为供应商报告的缓存读取 token 占全部输入 token 的比例。工具缓存单独看 `round_tools.top_level_read_cache`，仅统计顶层调用。
- 重试决策和完成的阶段增量写入 SQLite。请求未结束就强制退出时，最终尝试明细可能缺失。旧会话无法补测。

## 只读查询

用以下查询在本机查找最近写入的慢请求。位置号可用于查相邻工具和阶段事件。

```sh
sqlite3 -readonly -header -column ~/.harness/data.db <<'SQL'
SELECT session_id, position,
       body ->> '$.round' AS round,
       body ->> '$.model' AS model,
       body ->> '$.duration_ms' AS total_ms,
       body ->> '$.ttft_ms' AS first_byte_ms,
       body ->> '$.first_output_ms' AS output_start_ms,
       body ->> '$.backoff_ms' AS backoff_ms,
       body ->> '$.attempts[0].status' AS initial_http,
       body ->> '$.http_status' AS final_http,
       json_array_length(body,'$.attempts') AS attempts
FROM trajectory
WHERE body ->> '$.type' = 'request'
  AND body ->> '$.duration_ms' >= 10000
ORDER BY body ->> '$.started_at_ms' DESC LIMIT 30;
SQL
```

## 长任务诊断

- 请求详情中的 `effort` 和 `max_output_tokens` 来自合并额外参数后的请求体。输出预算包含推理。网关返回 `reasoning_tokens` 且数值有效时，`non_reasoning_ratio` 为扣除推理后的输出占比，包含工具参数。网关缺失该值时，界面仅在观察到推理流时显示最后一次尝试的字节占比，不能据此推算 Token。
- 对于 Responses 协议，如果网关提供有效的推理 Token 计数，且没有需要回传的推理项（加密内容，或 DeepSeek 的明文推理），下一轮上下文估算会扣除这部分推理。用量和计费统计保持不变。
- DeepSeek 提前压缩要求已有上下文计数和至少 12 条消息。`round_model.checkpoint_input_tokens` 为上一轮实际输入，`checkpoint_threshold` 通常为 16 万，上一轮缓存命中率至少 80% 时为 24 万。`checkpoint_deferred` 区分等待高命中阈值（`warm_cache`）和输入量尚小（`input_below_threshold`）。每个用户回合最多尝试两次，间隔至少 12 轮请求，失败后不再提前尝试。手动压缩、窗口压力和超窗恢复独立处理。
- 查看 `purpose=compact` 的请求即可定位生成摘要时的缓存命中情况。HTTP 成功但摘要被截断时，新轨迹中 `ok=false` 且 `stop_reason=max_tokens`，保留原历史。`overflow_retries` 大于零表示本次请求在超窗后缩短过历史副本。成功压缩后，`purpose=main` 且 `after_compaction=true` 的请求开始使用较短的历史，未命中的部分需要重新缓存。
- `compared_to_main` 对照最近一次成功主请求的系统提示、按顺序序列化的工具定义、模型和缓存相关设置（含推理强度与输出上限）。只写入 `system_matches`、`tools_match`、`settings_match` 三个布尔值，缺少对照时为 null。三项一致也不能证明历史完全相同、网关路由未变或缓存仍有效。实际命中以服务返回的 `usage.cache_read_tokens` 为准。
- `round_tools.commands` 统计前台慢命令（至少 30 秒）、超时和跳过次数。同一工作目录的相同命令连续超时两次后，最近一次超时起 5 分钟内跳过重复执行。新用户输入或被跟踪的文件变更会重置记录。
- 连续单次查找会提示模型合并操作。Code Mode 可用 `views` 或 `Promise.all` 并发执行相互独立的 read、grep、glob，每项仍通过原工具权限检查。
