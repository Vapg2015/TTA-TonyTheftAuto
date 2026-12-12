# Antigravity Cheat Sheet (Token-Saver Routine)

1. **Planejamento arquitetural:** `/plan-project <ideia ou módulo>` (use **Gemini Pro / Claude Sonnet**) -> aprove o plano e dê `/clear`.
2. **Setup local do ambiente:** Copie `victory.example.toml` para `victory.toml` (apontando `game_dir`, `cache_dir` e `data_dir` fora do repositório) e rode `cargo xtask install-hooks` -> dê `/clear`.
3. **Nova funcionalidade:** Use `/feature <descrição>` (1 feature por sessão/worktree) -> após os testes, `cargo xtask policy` e commit local, dê `/clear`.
4. **Correção rápida:** Use `/bugfix <erro>` com **Gemini Flash** (economiza cota e não gera docs pesadas em `plans/documentacao/`).
5. **Pausa no meio da tarefa:** Rode `/compact` antes de parar >10 min (preserva o contexto útil e economiza tokens).
6. **Dúvida rápida no meio do código:** Use `/btw <pergunta>` (ou pergunte pontualmente com `@arquivo`) para não inflar o histórico principal.
7. **Evitar busca cega:** Sempre aponte a crate/arquivo exato com `@crates/victory-gpu/src/...` ou `@tests/...` nos prompts manuais (nunca escaneie `target/`).
8. **Monitorar cota (5h / semanal):** Cheque `/usage` antes de iniciar refatorações longas de shaders/D3D12 ou paralelizar worktrees.
9. **Fim de cota de agentes:** Continue editando usando o **autocompletar (Tab)** nativo (não consome cota de agente).
10. **Regra de ouro:** Commit local automático concluído? Sempre execute `/clear` (ou clique em `+` New Chat) antes da próxima tarefa.
