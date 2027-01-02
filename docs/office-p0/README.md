# Office P0 基线（Baseline & Protection）

第二阶段 Office 计划 P0 阶段的全部产物索引。P0 只固定现状、补样本、补清单与基线记录，
不改变编辑器核心架构（P1 文档事务/选区由另一会话并行实现）。

## 产物

| 路径 | 说明 |
|---|---|
| `docs/office-p0/acceptance.md` | P0 验收文档：样本摘要、能力矩阵、未验证项、已知限制、重跑命令 |
| `docs/office-p0/capabilities.json` | 机器可读能力表（pptx/xlsx/docx × inspect/read/preview/edit/writeback/audit，后端、未支持项、只读原因、UI 文案位置） |
| `docs/office-p0/capabilities.zh-CN.md` | 能力表中文说明 |
| `docs/office-p0/generated/build-and-dependencies.json` | 构建与依赖清单（GenOffice 固定提交、NOTICE、锁文件、按 slides/sheets/docs 通道记录、运行时包与许可） |
| `docs/office-p0/generated/fixture-behavior.json` | 现有构建对 28 个样本的真实 HTTP 行为（open/text/slides/default/inspect） |
| `docs/office-p0/generated/performance-baseline.json` | 现状性能基线（打开/首帧/编辑/保存/重开，5 次迭代，首次冷启动单列） |
| `docs/office-p0/screenshots/README.md` | 截图状态说明（P0 未新拍桌面截图，仅引用上一轮素材） |
| `tests/fixtures/office-p0/` | 基线 3 份 + 补充 1 份 + 空白 6 + 边缘 9 + 异常 9 = 28 个 Office 样本及 `manifest.json` |
| `scripts/office-p0/` | 生成、探测、基准、校验脚本（见 `scripts/office-p0/README.md`） |
| `tests/office-p0.test.mjs` | 只读本地校验测试（node:test，不启动桌面、不跑全量） |

## 快速重跑

```sh
node scripts/office-p0/verify.mjs
node --test tests/office-p0.test.mjs
```

完整命令（重新生成样本/清单/基线）见 `docs/office-p0/acceptance.md` 的“重跑命令”。
