# Fase 0: Baseline de CI, Correção de Corrida WARP e Suíte de Testes em `/tests`

> **Data:** 2026-11-25  
> **Hardware de Validação:** Intel Core i7-12700KF (20 threads) | NVIDIA RTX 4070 12GB | 32GB RAM | Windows 11 x64

---

## 1. Contexto e Motivação

Ao executar pela primeira vez a bateria completa de verificação do repositório (`cargo xtask policy`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` e `cargo test --workspace --locked`) na árvore base (`d827419`), foram identificados quatro impedimentos para um ciclo de desenvolvimento confiável guiado por testes:

1. **Ausência de um pacote de suíte de testes integrado em `/tests`:** O workspace virtual do Cargo (`Cargo.toml`) não incluía `/tests` como membro, impossibilitando a execução automática de testes adicionados diretamente na pasta `/tests` via `cargo test --workspace`.
2. **Violação da Asset Policy no log de diagnóstico (`diagnostics/timing-run-2026-11-25.txt`):** O log commitado em `44bff61` tinha `3.311.492 bytes` (~3,15 MiB), ultrapassando o teto `MAX_FILE_SIZE = 512 KiB` (`524.288 bytes`) de `xtask/src/policy.rs` e falhando `policy::tests::repository_passes_policy`.
3. **Condição de corrida entre thread groups em `victory-gpu`:** O teste `indirect::tests::warp_budget_saturates_without_wraparound_and_preserves_draw_fields` (`crates/victory-gpu/src/indirect.rs`) despacha 128 registros (2 grupos de 64 threads) no adaptador WARP multithread. Como o D3D12 não garante ordem de execução entre thread groups distintos, quando o Grupo 1 (`64..127`) executa o `InterlockedCompareExchange` no orçamento de `1 << 27` antes do Grupo 0 (`0..63`), o Grupo 1 consome legitimamente o orçamento com seus dois primeiros registros (`[64, 65]`), mas a asserção antiga exigia exclusivamente `[1, 2]`.
4. **11 avisos de Clippy sob `-D warnings` em `crates/victory-gpu`:** Impediam a passagem dos jobs de CI definidos em `.github/workflows/ci.yml`.

---

## 2. Arquivos e Módulos Alterados

| Arquivo | Alteração Realizada |
|---------|---------------------|
| `Cargo.toml` | Adicionado `"tests"` aos `members` do workspace e mantidos `tests/fixtures` e `tests/fixtures/hle-probe` em `exclude`. |
| `tests/Cargo.toml` | Criado o crate `victory-tests` com `[lib] path = "suite.rs"` e `[[test]] name = "phase0_baseline" path = "phase0_baseline.rs"`, herdando `[lints] workspace = true`. |
| `tests/suite.rs` | Helper compartilhado `workspace_root()` para a suíte raiz `/tests`. |
| `tests/phase0_baseline.rs` | Testes de integração para limites da asset policy, `ensure_outside_repo` e perfis de console (`SeriesX`/`SeriesS`). |
| `crates/victory-gpu/src/indirect.rs` | Corrigida a asserção de grupo vencedor (`[1, 2]` ou `[64, 65]`) em `warp_budget_saturates_without_wraparound_and_preserves_draw_fields`; prefixado campo não lido `_depth_written` na struct de benchmark `Rig`. |
| `crates/victory-gpu/src/inplace.rs` | Liberado explicitamente `rig` (`drop(rig)`) antes de `drop(placed)` e adicionada espera curta (até 500 ms em passos de 5 ms) para o despinning assíncrono do heap no dispositivo WARP singleton compartilhado entre testes paralelos antes de `VirtualFree(..., MEM_DECOMMIT)` em `warp_a_title_buffer_in_place_shows_its_bytes_at_its_offset`. |
| `crates/victory-gpu/src/resource.rs` | Adicionado `#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]` em `placed_filler_twins()` (seguindo o padrão de `pipeline.rs`). |
| `crates/victory-gpu/src/fpsbox.rs` | Substituído `contains_key` + `insert` por `Entry::Vacant` (`clippy::map_entry`). |
| `crates/victory-gpu/src/draw.rs` | Substituído `sort_unstable_by` por `sort_unstable_by_key(Reverse)` e `% 256 == 0` por `.is_multiple_of(256)`. |
| `crates/victory-gpu/src/pipeline/library.rs` | Colapsado `if` aninhado com `let` chain (`clippy::collapsible_if`). |
| `crates/victory-gpu/src/queue.rs`, `shadow.rs`, `watch.rs` | Substituídas verificações manuais `% N == 0` / `!= 0` por `.is_multiple_of(N)`. |
| `diagnostics/timing-run-2026-11-25.txt` e `diagnostics/README.md` | Recortado para `373.481 bytes` preservando as 107 linhas iniciais de inicialização e as últimas 1.200 linhas com todos os blocos de métricas de mundo, atualizado `diagnostics/README.md`. |

---

## 3. Variáveis de Ambiente / Configurações

Nenhuma nova variável `VICTORY_*` foi introduzida nesta fase.

---

## 4. Testes Adicionados em `/tests`

Arquivo: [`tests/phase0_baseline.rs`](../../tests/phase0_baseline.rs)
1. `timing_log_stays_under_asset_policy_limit_and_keeps_key_metrics`: Garante que `diagnostics/timing-run-2026-11-25.txt` respeita o limite de 512 KiB, não contém bytes `NUL`, é UTF-8 válido e mantém os marcadores essenciais de telemetria (`the card's time by command (timing run)`, `framelog: usual frame`, `copies per frame:`, `host copies in the card's memory:`, `host wave lanes min=32 max=32`).
2. `asset_policy_rejects_repo_subfolders_and_accepts_external_temp_dir`: Valida que `victory_core::ensure_outside_repo` recusa diretórios internos (`/plans`, `/tests`, `/diagnostics`, `/cache`) e aceita caminhos fora do repositório.
3. `console_profile_exposes_series_x_defaults_and_switching`: Valida a configuração e alternância dos perfis `Console::SeriesX` e `Console::SeriesS` usados pela camada HLE.

Como executar:
```powershell
cargo test -p victory-tests --locked
cargo test --workspace --locked
```

---

## 5. Resultados de Verificação

- **`cargo xtask policy`:** Validado após o recorte do log e criação da documentação.
- **`cargo clippy --workspace --all-targets --locked -- -D warnings`:** Zero avisos / zero erros.
- **`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`:** Zero avisos / zero erros.
- **`cargo test --workspace --locked`:** Todos os testes unitários e de integração (incluindo `victory-tests`, `victory-gpu` e `xtask`) aprovados, além de repetição do teste `warp_budget_saturates_without_wraparound_and_preserves_draw_fields` para confirmar ausência de flakiness.

---

## 6. Incertezas e Limitações

Nenhuma incerteza pendente nesta fase. A validação em runtime com o executável do jogo permanece pendente até o usuário fornecer o dump em `victory.toml`.
