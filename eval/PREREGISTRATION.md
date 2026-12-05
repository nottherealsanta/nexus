# Instruction-text ablation: pre-registered prune rule

Written 2026-12-05, before any eval run. Harness lives outside the repo (`~/nexus-eval`).

Score per run (0–10) = 6 × (hidden tests + stress probes pass fraction) + 4 × (blinded judge
rubric fraction; judge is a different model family from the agent).
Per condition and task: median of 3 replicates. Condition score = mean of its per-task medians.

Conditions (commits on the task's base that differ only in instruction text):
- A: full instructions (AGENTS.md, all `.agents/skills`, docs/, ARCHITECTURE.md, plans/, reports/).
- B: domain-only (A minus the generic third-party skills, plans/ and reports/).
- C: minimal root AGENTS.md only; no skills, docs/, ARCHITECTURE.md, plans/, reports/.

Text groups under test:
- A\B: generic third-party skills (`.agents/skills/*` not `nexus-*`), plans/ and reports/ as agent context.
- B\C: AGENTS.md beyond the minimal root file, `nexus-*` skills, docs/, ARCHITECTURE.md.

Rules:
1. Keep A\B only if score(A) − score(B) ≥ 2. Otherwise delete the generic skills. (plans/ and
   reports/*.md are project state, not instructions; they stay but lose their AGENTS.md pointer.)
2. Keep B\C only if score(B) − score(C) ≥ 2. Otherwise AGENTS.md shrinks to the C file plus the
   rules no automated check covers; `nexus-*` skills are deleted except where they wrap a script
   a test or the launcher needs; docs/ files never opened in any A/B run are deleted, and opened
   ones are kept only after pruning to content that cannot be derived from code.
3. Whatever the scores, any skill or doc that was never opened in an A/B run and is not referenced
   by code or tests is reported as "never opened" and decided by rules 1–2.
4. If a larger set scores ≥ 2 lower than the smaller set on either task, it is harmful and is
   deleted even if rule 1 or 2 would keep it.
5. No re-runs to change an outcome; the result stands. Infrastructure failures (harness crash,
   provider outage) are re-run and reported.
