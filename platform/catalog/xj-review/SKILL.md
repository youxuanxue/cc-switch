---
name: xj-review
description: >-
  Run xj-review code review to merge-ready state. Use for review/代码审查/PR review/diff review/merge-ready checks; runs mechanical gates first and never merges without user authorization.
---

# xj-review — 代码审查（三端通用 skill）

对当前项目进行代码审查。审查范围由调用参数给出——Claude Code/Cursor 用 `/xj-review <范围>`，Codex 用 `$xj-review` 显式提及或直接描述"review 这个 diff/PR/#编号"。范围可以是 PR 号（如 `#63`）、文件、commit 范围。

如果未指定审查范围，则审查最近 24 小时内的所有 commit。

## 0. 机械门禁先行（确定性优于肉眼）

在做任何模型判断之前，先跑项目的确定性门禁，把它的结论当作 ground-truth，**不要用模型重新肉眼判断脚本已经机械覆盖的项**。这是「确定性自动化运营和运维」原则：能机械化的检查由脚本承载，模型只补脚本覆盖不到的判断残差。

1. 若项目存在 `scripts/preflight.sh`，先用本 skill 自带 helper 判定入口 preflight 是否可复用；PR 审查语境（`--base origin/main`）下传同一个 base：

   ```bash
   python3 <xj-review-skill-dir>/scripts/preflight_fresh.py check \
     --base origin/main \
     --log /tmp/xj-review-preflight.txt \
     --json
   ```

   只有 helper 返回 `fresh=true` 时才跳过入口 full preflight。fresh 证明由脚本机械判定，模型不要凭记忆推断：当前 `HEAD`、clean worktree/index、base SHA、preflight/dev-rules 入口脚本 fingerprint 必须匹配本地成功 stamp，或 GitHub `preflight` check / workflow job 必须对同一 `HEAD` 通过。helper 会把可复用证据 materialize 成 `/tmp/xj-review-preflight.txt`，供后续 `pipeline find` 继续消费。

   若 `fresh=false` 或 helper 不可用，立即运行 full preflight 并记录成功结果：

   ```bash
   preflight_status=0
   bash -o pipefail -c 'PREFLIGHT_BASE=origin/main bash scripts/preflight.sh 2>&1 | tee /tmp/xj-review-preflight.txt' || preflight_status=$?
   python3 <xj-review-skill-dir>/scripts/preflight_fresh.py record \
     --base origin/main \
     --log /tmp/xj-review-preflight.txt \
     --status "$preflight_status" \
     --json
   ```

   即使 `preflight_status != 0`，也继续执行下一步 `pipeline find` 解析 `/tmp/xj-review-preflight.txt`；preflight 的 `FAIL:` 段由脚本转成 finding，不要停在 shell 非零退出上。

   该脚本已机械覆盖以下原本写在本 skill prose 里的检查（逐项 FAIL 直接转成 finding，无需模型再判断）：Web surface 对齐/分层依赖/高风险审批锚点/release skip-ci/workflow 硬失败 pattern/review 与 skill manifest schema/删文件悬空引用/**存在性测试**/`docs/approved` frontmatter 不变量/本地 linter（ruff 等，含**未用 import F401**）。

   若项目没有 `scripts/preflight.sh`，但有其他名字的等价机械门禁脚本（如 dev-rules 自身的 `verify-rules.sh`），直接运行等价脚本，不走 freshness 复用；结论同样视为 ground-truth。判定优先级：`scripts/preflight.sh` → 项目根的等价脚本（`verify-rules.sh` / `Makefile check` 目标等）→ §0.3 fallback。

2. **preflight 文本的解析交给确定性脚本，不要让模型肉眼转 finding。** 运行 `pipeline find`（脚本在 dev-rules submodule 内自包含；审 dev-rules 仓库自身时去掉 `dev-rules/` 前缀，与 `loop_state.py` 同）：

   ```bash
   python3 <xj-review-skill-dir>/scripts/review/pipeline.py find --scope origin/main...HEAD --preflight /tmp/xj-review-preflight.txt --json
   ```

   它机械产出三样：每个 preflight `FAIL:` 段 → 一条 `severity≥high` finding 草稿（**置信度高于模型推断**，直接进 findings）；warn-only 点（`|| true` / `--no-verify` / `except: pass`）→ 候选清单（机械保证**召回**，模型逐项判断是否掩盖真实失败、合法 cleanup 放过）；diff 的「文件 × 维度」扇出矩阵，界定每个并行审查单元。preflight `PASS` 的维度不再由模型重复质疑。

3. 上述脚本均不存在、或某检查 `skip`（前置工件缺失）时，该维度才回退到模型判断，并在 finding 里注明"机械门禁缺位"——按下方「确定性自动化运营和运维」准则，这本身可能就是一条 finding。

4. 脚本天然覆盖不到、需要模型判断的残差（见 §3 与严格 merge-ready 准则）：意图是否超范围、过度抽象、命名复杂度、重复维护、UI 入口过多、文档与代码各讲一遍等设计/语义问题。

## 1. 风险与审查深度

风险分级直接遵循 `rules/product-dev.mdc`，不要在本 skill 里另写一套判定标准。输出使用：

- `low`
- `normal`
- `high`

审查模式：

- `concise`：低风险 / 常规风险默认模式，只找阻塞问题、真实风险、缺失验证。
- `full_conformance`：仅高风险或用户明确要求严格符合性审查时使用。

## 2. 按需读取基线

只有高风险审查、变更显式触达这些基线，或存在常规风险 spec delta 时，才读取：

1. `docs/spec-delta-*.md` — 常规风险行为变更的最小 intent 载体，只用于理解意图。
2. `docs/approved/` — 高风险人工审批基线。
3. `.testing/user-stories/` — User Story 与验收标准。
4. `CLAUDE.md` — 项目架构约束。

加载 `docs/approved/` 时检查 frontmatter：

- `approved_by: pending`：标注为未审批产物，不作为符合性基线。
- 缺少元数据头：标注为缺少审批元数据，仍可参考但降低置信度。
- `approved_by` 为具体人名：作为符合性基线。

## 3. 审查顺序

### 3.0 先上帝视角通览（Jobs 高度，先于逐行读 diff）

读 diff 之前先退到整个系统的高度，把这次变更当成一件要"自豪地展示"的成品，用乔布斯五条标准整体审一遍——"该不该存在 / 有没有让整体更简洁"只有从这个高度看得见，逐行读代码反而看不见。五条标准源 `digital-clone-research.md §一`，不在此另立第二套：

1. **聚焦**：只做一件事并做到极致？有没有夹带"顺便加的"功能 / 开关 / 配置？问"为做成这一件，作者对哪些'也不错'的事说了不"——说不出就是没聚焦。
2. **简洁**：合并后整体"看起来显然没有多余的东西"吗？净复杂度是降是升？为想象中的未来加的抽象、留待将来的导出、多此一举的 flag 都是反面。
3. **端到端体验**：使用者（调用方 / 运维 / 下一个 agent）感知到的是完整旅程还是被拼接的碎片？契约 / 文档 / CLI / 错误信息前后一致，还是各讲一遍？
4. **设计即工作方式**：新 API / CLI / 数据结构让调用者觉得"就该是这样"吗？命名复杂度高于真实语义、要靠注释才解释得通的设计都不及格。
5. **精品意识**：整体能"自豪地展示"，还是夹着"先这样、以后再说"的将就？宁可少做，做出来的每一处都达标。

通览先于逐行：哪条标准被违背，它就是本次审查的主线 finding，逐行细节服从于它。把违背落成可操作 finding 时走 §4「Jobs 哲学违背」的必报清单，并先过 §4「方向校准」「自指校准」两道闸——不把"减少自动化"误当改进、不把 prose 仓库的交付内容本身误当违背。

确认整体高度无虞后，再按 `Intent → Code → Validation` 逐层分析：

1. 先确认变更意图是否清楚且未超范围。
2. 再看代码是否符合意图与既有架构。
3. 最后看验证证据是否覆盖关键正向、负向和回归场景。

扇出维度由确定性查表给出，模型不再每轮回忆该审哪些——运行 `pipeline dimensions`：

```bash
python3 <xj-review-skill-dir>/scripts/review/pipeline.py dimensions --risk <low|normal|high> --mode <concise|full_conformance> --json
```

按返回的每个维度 × 上一步 `find` 扇出矩阵里的文件，逐 (维度, 文件) 单元做真判断。各维度覆盖：

- `code-quality`：逻辑错误、边界问题、异常处理、命名、无谓复杂度。
- `security`：密钥、注入、XSS、权限边界。
- `test-coverage`：新增功能测试、bug 复现测试、负向场景、禁止存在性测试。
- `architecture`：分层依赖、公共契约同步、Web surface 对齐或 `no-web-impact` 说明、上游覆盖风险与 sentinel / registry 锚点是否对齐。
- `input-safety`：路径穿越、输入验证、不可信数据边界。
- `design-quality`：先经 §3.0 上帝视角通览，再看是否违背 Jobs 哲学 / 确定性自动化运营和运维原则（判据见下方严格 merge-ready 两条必报，同一标准适用所有风险等级）。
- `scope-creep`：out-of-scope 顺手问题、非冗余注释、TODO/FIXME/HACK、复制粘贴遗留、跨模块影响。

`concise`（低 / 常规默认）只发上述阻塞维度；`full_conformance`（高风险或明确要求）才加 `conformance` 维度：逐项符合性检查代码 ↔ 设计文档 / API 契约 / 验收标准 / 技术选型 / 任务边界，每个 conformance finding 必须引用审批产物路径和章节。

### 上游覆盖门禁自问（模型残差，PR 必做）

当 PR 新增 / 修改 TokenKey 自有行为，或触达上游同步热点、sentinel / override marker 相关文件时，reviewer 必须主动自问"需要增加防止上游覆盖写的门禁吗？"。这不是要求每个 bug fix 都加 sentinel，而是判断现有机械门禁有没有锚住真正的语义：

1. 这是不是 load-bearing 行为？典型包括路由 / 调度、计费、鉴权 / 缓存、账号可用性、fingerprint / mimicry、admin 操作、deploy / runbook 自动化。
2. 下一次 upstream merge / refactor 是否可能静默冲掉它，且普通单测或 smoke 仍可能通过？
3. 现有锚点是否覆盖真实语义，而不只是覆盖文件存在？有效锚点通常至少包含关键 call site、实现入口、聚焦回归测试；必要时还要落到 sentinel registry、`check-registry-update-gate` 或 `upstream-override-marker` 能识别的位置。

结论规则：

- 如果答案指向"会被上游覆盖且现有锚点不足"，必须作为 finding 要求补 focused regression test / sentinel / registry 锚点；若是常规风险且修复范围清楚，进入 needs-fix 闭环直接补。
- `sentinel-registry-reviewed` / override marker 只能说明"人审过这次 registry 影响"，不能替代语义锚点。只有 reviewer 明确判断没有新增或变化的 load-bearing 锚点需求时，marker 才足够。
- 不为纯样式、文案、一次性迁移、局部无上游同步面的内部整理强制加 sentinel；这类只按正常测试覆盖判断。

### 扇出管线（确定性 helper：召回归脚本、判断归模型）

四个子命令把可机械化的「枚举 / 解析 / 召回 / 排序去重」从 prose 下沉为脚本，模型只做不可化约判断（convention §75 vs §77）：`find`（preflight 解析 + 扇出矩阵，§0）→ 逐单元审出 raw findings → `adversarial-verify`（两道闸触发器机械召回，见 §4）→ `dedup`（归一化去重 + severity 排序 + R-00x 编号，输出 `review.schema.json` 兼容）。`pipeline` 无状态、不碰 git/gh；有状态的熔断 / gate / CI 跟踪是 `loop_state.py`（§4），两者正交。

`adversarial-verify` / `dedup` 的 findings 输入必须显式选一种，禁止把 JSON 文本误当文件名：

```bash
python3 <xj-review-skill-dir>/scripts/review/pipeline.py adversarial-verify --findings-file /tmp/raw-findings.json --json
python3 <xj-review-skill-dir>/scripts/review/pipeline.py dedup --findings-file - --json < /tmp/verified-findings.json
python3 <xj-review-skill-dir>/scripts/review/pipeline.py dedup --findings-json "$verified_findings_json" --json
```

`--findings-file -` 读 stdin；`--findings PATH` 仅是旧文件参数的兼容别名。`--findings-file` 与 `--findings-json` 互斥。

## 4. 默认输出：只服务当下决策

默认只在对话中输出精简结果，不创建 `.reviews/*.json` 或 `.reviews/*.md`：

```text
risk_level: low | normal | high
review_mode: concise | full_conformance
decision: merge-ready | needs-fix | needs-design-review
validation_gaps: none | [...]
findings:
- [R-001] severity category file:line — description
  suggested_fix: ...
```

默认只输出值得打断作者的发现：

- `critical` / `high`：默认输出。
- `medium` / `low`：仅在确实值得立即处理时输出。

findings 列表的去重、severity 排序与 `R-00x` 编号由 `pipeline dedup` 机械产出（消费 `adversarial-verify` 的 `verify_flags` 输出）；模型不手工去重，只在 dedup 输出上补判断。

没有发现阻塞问题时，直接给 `merge-ready`，不要生成空报告文件。

### 严格 merge-ready 准则（PR 审查上下文必须遵循）

当审查的是一个进行中的 PR（即 `--base origin/main`，目标是判断是否可合并），`merge-ready` 必须**收敛与严格**：

- **零 `medium+` finding**：`critical` / `high` / `medium` 中任一非零都不得发 `merge-ready`，必须 `needs-fix` 并 loop。
- **顺手发现的 out-of-scope 问题必须列入 finding**：审查过程中如果路过看到与本 PR 无关但确实存在的问题（命名混乱、注释陈旧、复制粘贴遗留、零调用函数、未使用的 import / 配置 / 路由），必须列出。理由：reviewer 已经在文件里了，让作者顺手修的成本远低于以后单独开 PR。**不允许"留待后续"作为搪塞**——除非该问题本身够大、值得独立 PR 评审，此时仍需在 finding 中明示"建议开独立 PR"并继续保持 `needs-fix`。
- **Jobs 哲学违背必须列入 finding（§3.0 上帝视角通览得到的违背在 PR 强模式下必报）**：过度抽象（为想象中的未来需求建抽象层）、重复维护（同一信息存两处需手同步）、多此一举的开关 / 配置项 / feature flag、复制粘贴未消除、命名复杂度高于实际语义、UI 入口过多、文档与代码各讲一遍。
- **确定性自动化运营和运维原则违背必须列入 finding**：流程依赖人记忆（"以后注意"、"下次记得"）、`|| true` 类静默吞错、本可机械化检查但写成 prose 规则、preflight / hook / 自动化缺位、提交一次发现的问题不固化为 check。
  - **自指校准（被审对象本身是 prose-rules 载体时——`rules/*.mdc` / `commands/*.md` / `SKILL.md`，典型即 dev-rules 自身）**：「本可机械化却写成 prose」这条对此类仓库**假阳近乎必然，不是"低"**（prose 本就是这类文件的交付物）。发此 finding 前必须先区分：prose 编码的是**确定性计算**（计数 / 解析 / 查表 / 状态派生——`convention §75`）→ 真 finding；是**不可化约的判断或交付内容本身**（选题、架构权衡、风险里的爆炸半径判断——`convention §77` 过度机械化亦是反模式）→ **不报**。报之前必须指名具体哪一步可机械化、由什么脚本承载；指不出就降为提问，不直接发 finding。
- **方向校准（发上面两类判断 finding 前先做）**：先把这条 finding 对齐 global `CLAUDE.md §1` 的确定性自动化运营和运维原则。**若一条 finding 会减少自动化 / 自主闭环 / 杠杆**（建议把自动步骤改回人工、拆掉闭环、加审批摩擦、为"更可控"砍掉 agent 自主性），在该原则下它几乎必然是反的——确定性自动化偏好更自主的闭合，不是更多人工（团队协同照旧，只是把可自动的交给 agent）。最坏的 finding 不是漏报，是反方向推 PR；方向拿不准时降级为提问，不要直接发成 finding。
- **循环直到收敛是 agent 默认行为，不是把责任甩给用户**。发 `needs-fix` 后立即进入修复闭环（见下），不要止步于"输出 finding 等用户处理"。

### needs-fix → 修复闭环（默认 agent 主动推进）

确定性自动化运营和运维：reviewer 工作不是发现问题，而是把 PR 推到可合并状态。`needs-fix` 触发以下默认动作，**不再等用户单独发出"请修复"指令**。

**循环计数与熔断不由模型手数。** 四个阈值——大循环（§115/§128 合并预算）、同一脚本连续失败、同一 finding 未修掉、同一 CI job 连续失败——全部由确定性脚本 `loop_state.py` 派生（阈值是查表，正属「确定性自动化运营和运维」必须脚本化的类目）。模型只在决策点调用它并**逐字转发** `verdict=`；读到 `verdict=halt` 立即 stop-the-line（全局 `CLAUDE.md` §2）：把 `reason=` 明示给用户、停止循环，不要自己判断"第几轮"。脚本在 dev-rules submodule 内、自包含可直接按路径执行——下文统一写 `<xj-review-skill-dir>/scripts/review/loop_state.py`（**审 dev-rules 仓库自身时去掉 `dev-rules/` 前缀**）；状态存 `/tmp`，按 `--key` 隔离。`--key` 用 PR 标识（如 `owner/repo#123`），进入闭环时初始化一次，并把 §1 判定的 `risk_level` 传进去（风险判定仍是模型判断，脚本只据此施加确定性后果——**高风险在 push 前 halt**，见步骤 4）：

```bash
python3 <xj-review-skill-dir>/scripts/review/loop_state.py init --key <owner/repo#PR> --risk <low|normal|high>
```

1. **每轮开始登记大循环**：`python3 <xj-review-skill-dir>/scripts/review/loop_state.py round-start --key <K>`，转发 `verdict`；halt 即停。
2. **逐 finding 修**：按 `critical → high → medium → low` 顺序处理；同级按 R-编号。`suggested_fix` 是参考，不是契约——以理解问题本质优先。
3. **每轮必跑机械门禁**：修复后不得用 §0 的 freshness helper 跳过 full preflight；旧证明只覆盖旧 tree。直接运行 `scripts/preflight.sh`（无则项目等价物如 `verify-rules.sh`），加上项目 unit/integration 测试套件与相关 linter。每跑一个门禁脚本登记一次结果，失败就修：
   ```bash
   python3 <xj-review-skill-dir>/scripts/review/loop_state.py record --key <K> --kind script --id <preflight|pytest|ruff|...> --outcome <pass|fail>
   ```
4. **commit（可本地） → push 前过 gate**：commit message 推荐 `fix(scope): address R-001..R-NNN — <summary>` 形态；遵循项目的 commit marker 规则（`no-web-impact` 等）。本地 commit 便宜可逆、直接做；但 **push 是推进 PR 的对外动作，push 前必须过 gate**：
   ```bash
   python3 <xj-review-skill-dir>/scripts/review/loop_state.py gate --key <K>
   ```
   - `verdict=continue`（低 / 常规风险）→ 正常 push。
   - `verdict=halt`（高风险）→ **不要 push**：把已 commit 的 fix diff 呈给用户、等其明确批准再 push。高风险审批是确定性自动化运营和运维原则唯一保留的人类介入点（global `CLAUDE.md §1`、product-dev §180 审批锚点），agent 不替用户跨这道门。
   **禁止** `--amend` 已 push 的 commit、`git push --force`、跳 hook（紧急回滚由用户授权后单独走）。
5. **自我 re-review**：重跑本 skill §0-§3。每条仍未修掉的 finding 登记一次，直到 `decision: merge-ready` 且零 medium+ finding 再进入下一节：
   ```bash
   python3 <xj-review-skill-dir>/scripts/review/loop_state.py record --key <K> --kind finding --id R-NNN --outcome <pass|fail>
   ```
6. **熔断**：以上任一 `round-start` / `record` 返回 `verdict=halt` 即暂停并明示 `reason=`，等用户介入。脚本已把 §115 与 §128 合并为单一大循环预算（上限即脚本里的 `ROUND_CAP`，本文不复述具体数字以免与脚本漂移；`fix → CI fail → fix` 整条链共享，见下节），模型不再无限循环、也不再手数——同一问题反复失败的 stop-the-line 由脚本机械保证。

修复期间用户给新指令永远 trumps 这个闭环。修复需要破坏性动作（删数据、动他人分支、`--force`、跳 hook）才向用户确认；普通 code/test/doc 改动直接做。

### merge-ready 之后：follow through 到 CI 全绿

`merge-ready` 不是 reviewer 的终点。在 PR 上下文里它只是"代码本身可以合"，**PR 真正进入待合并要 CI 全绿**。这一段也是默认 agent 闭环，不是甩给用户的 checklist：

1. **盯 CI**：审查的是 GitHub PR 时，先读取当前 PR head，再调用本 skill 的确定性 waiter；不要解析 `gh pr checks --watch` 的人类格式化输出，也不要只看 branch protection required list：
   ```bash
   head_sha="$(gh pr view <num> --json headRefOid --jq .headRefOid)"
   python3 <xj-review-skill-dir>/scripts/ci_wait.py <num> \
     --expected-head "$head_sha" \
     --json
   ```
   helper 内部阻塞直到所有 check 终态，并在每次读取时校验同一 head。exit `0` = 全部 success/skipped，`1` = check 失败，`2` = 查询/数据错误或 head 已变化，`3` = timeout。空 rollup 默认继续等待，只有明确确认该仓库无 CI 时才传 `--allow-no-checks`。外层不要再 sleep 轮询；需要更长等待时调大 `--timeout`。
2. **CI 全绿** → 低风险 PR 打 `risk:low` 标签并执行 `auto-merge-low-risk <PR号>`（dev-rules `global/bin`，另核 CI、发布/高风险路径），按其输出汇报；脚本拒绝或常规/高风险 PR 告诉用户："PR #N 已 merge-ready 且 CI 全绿，等你的合并指令"。
3. **CI 失败** → 立即诊断，**不允许** "finding 已修就交付、CI 留给以后"。每个进入终态的 CI job 登记一次（复用上节同一 `--key`，大循环预算自动合并，无需手数）：
   ```bash
   python3 <xj-review-skill-dir>/scripts/review/loop_state.py record --key <K> --kind ci-job --id <job-name> --outcome <pass|fail>
   ```
   - **瞬态故障**（runner 拉 PR merge ref 认证失败 / 镜像 503 / 网络 timeout 等，且代码侧未触达该 job 范围）：直接 `gh run rerun --failed`，继续监控，**不**登记为 fail。瞬态判定标准 = "同一 commit、同一 job 配置的其他平行 job 全过" + "故障描述指向 infra 而非代码"。
   - **真实失败**：登记 `--outcome fail`，把失败 job 当成新 finding，回到上一节修复闭环。
4. **熔断**：`record --kind ci-job` 返回 `verdict=halt`（同一 job 连续失败到上限）即暂停并明示 `reason=`。§115 / §128 的预算已在脚本里合并为单一大循环，由 `round-start` 统一推进——`fix → CI fail → fix` 整条链不会因分两节而各拿一份独立额度。
5. **用户打断永远 trumps**：等 CI 期间用户改主意（"算了别等了" / "先去做其他事"）随时可以暂停或切走，与修复闭环节同步。
6. **永远不直接调 `gh pr merge`**：Agent 合并的唯一入口是 `auto-merge-low-risk`（仅低风险）；其余合并属于用户授权动作，由 `~/.claude/settings.json` PreToolUse hook 机械兜底。即使过去用户给过类似 PR 的合并授权，本次也必须等本次的明确指令。

## 5. 持久化：PR comment 优先，本地文件按需

持久化只在以下情况发生：

- 用户明确要求"严格审查 / 留档 / record / 生成 JSON"。
- `review_mode=full_conformance` 且需要保留完整证据链。
- 用户要求写入 PR，或用户接受某条 finding 后要求记录到 PR。

### PR comment 是默认持久化载体

需要持久化且存在 GitHub PR 时，优先把 finding 写成 PR comment / review note，而不是本地孤儿文件。写 PR comment 属于共享状态：除非用户已经明确要求，否则先确认。

PR comment 正文给人读，不再注入隐藏 JSON marker——marker 的唯一消费者（历史校准命令）已删除，没有 consumer 还主动注入是「确定性自动化运营和运维」禁止的"过早工具化"。后续如确实需要重启校准，再统一讨论 marker 形式。

### 本地 JSON 只是严格/离线备选

只有用户明确要求本地记录时，才输出 `.reviews/review-$(date +%Y%m%d).json`。该 JSON 必须通过 `<xj-review-skill-dir>/scripts/review/`。`human_verdict` 仅用于离线校准 fallback；日常闭环优先来自 PR comment、回复、后续 diff、merge/close 状态。

Markdown 摘要只在以下情况生成：

- `review_mode=full_conformance` 且用户需要人类可读留档。
- 用户明确要求贴进 PR comment / review note。
- 需要从本地 JSON 生成离线审查记录。
