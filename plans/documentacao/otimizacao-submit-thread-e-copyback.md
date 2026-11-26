# Fase 2 — Otimização da Thread de Submissão, Copy-Back Seletivo e Afinidade de Threads (Intel i7-12700KF)

> **Data:** 2026-11-26  
> **Escopo:** Cache de blocos ausentes orientado a eventos (`VICTORY_ABSENT_ONCE`), copy-back adaptativo seletivo (`VICTORY_SELECTIVE_BACK`), e ajuste de afinidade híbrida e pool de DirectStorage para CPUs Alder Lake 8P+4E (Intel Core i7-12700KF).  
> **Hardware alvo:** Intel Core i7-12700KF (8 P-cores / 16 threads + 4 E-cores = 20 processadores lógicos) | NVIDIA RTX 4070 12 GB | 32 GB RAM | SSD 1 TB.

---

## 1. Contexto e Motivação

Com a estabilidade de lifetimes da GPU e da VRAM de 12 GB endurecida na Fase 1, o principal gargalo de frame rate identificado nos logs de referência (Runs 274–279) passou a ser a **thread de submissão na CPU** (~78–83 ms/frame nas primeiras salas, deixando a RTX 4070 ociosa por 12–40 ms/frame), agravado por três fontes de desperdício:

1. **Consultas repetitivas `VirtualQuery` sobre blocos não mapeados (`VICTORY_ABSENT_ONCE`):** Em áreas abertas, a thread de submissão realizava ~690.000 chamadas `VirtualQuery` em 20 segundos (~44 ms/frame) para blocos já conhecidos como ausentes. O cache anterior expirava em `100 ms` — tempo menor que a duração de frames longos (100–490 ms) — deixando escapar 50–60% das chamadas. Além disso, `protect_here` inseria blocos em `g.absent` sem registrá-los em `g.verified`, forçando uma consulta redundante já na checagem seguinte.
2. **Copy-back massivo de buffers nunca lidos pela CPU (`VICTORY_BACK_READS` → `VICTORY_SELECTIVE_BACK`):** O Run 277 mediu 497 GB copiados da GPU de volta para a memória do título em 49 minutos (42–70 MB/frame), sendo que **60%** nunca foram tocados antes da próxima escrita, **36%** apenas pelo refresh da própria camada, **3,8%** sobrescritos pela CPU e apenas **0,19%** potencialmente lidos pela CPU do título. Mesmo o código de observação em `backreads.rs` estava restrito a builds com `--features diagnostics`.
3. **Subaproveitamento e contenção de E-cores no Intel i7-12700KF:** Em `framelog.rs`, `keep_on_slow_cores` exigia `slow.len() >= 8` (pensado para o i7-14700KF de 12 E-cores), fazendo `VICTORY_DISK_CORES=slow` falhar silenciosamente no i7-12700KF (que possui **4 E-cores**). Ao mesmo tempo, `dstorage.rs` criava um pool igual ao total de processadores lógicos (20 workers), causando contenção 5:1 se fixado nos 4 E-cores ou competindo pelos P-cores durante streaming.

---

## 2. Arquivos e Módulos Alterados

| Arquivo | Alteração e Decisão Arquitetural |
|---------|------------------------------------|
| `crates/victory-gpu/src/watch.rs` | Introduzidos `ABSENT_EVENT_ONLY` (`u64::MAX`), `parse_absent_ms`, `absent_note_valid` e `title_memory_committed(at, len)`. `VICTORY_ABSENT_ONCE=1\|event` agora usa invalidação orientada a eventos por padrão (com `VICTORY_ABSENT_MS=1..=60000` como fallback opcional por TTL). `protect_here` já registra `g.verified` ao marcar `g.absent`, eliminando a reconsulta imediata. `writing()` e `title_memory_written()` também limpam blocos em `g.absent`/`g.verified`. `title_memory_committed` invalida `absent`/`verified` sem tocar `g.viewed` (evitando classificar memória privada write-watched como view de seção). Removido `#[cfg(feature = "diagnostics")]` de `stamp()` e da notificação `backreads::remapped()`. |
| `crates/victory-hle/src/modules/xmem.rs` | Em `XMemVirtualAlloc`, todo commit bem-sucedido (`kind & MEM_COMMIT != 0`) notifica `victory_gpu::title_memory_committed(at as usize, size)` para manter o cache orientado a eventos sempre coerente. |
| `crates/victory-gpu/src/backreads.rs` | Liberado em todos os builds Windows (não apenas `feature = "diagnostics"`). Implementada a máquina de estados determinística `SelectiveDecision` (`BackPolicy::Observing`, `BackPolicy::GpuOnly`, `BackPolicy::AlwaysCopyBack`) e o rastreador adaptativo `VICTORY_SELECTIVE_BACK=1\|alt`. Reaproveita o mecanismo sem falhas `VirtualUnlock` + `QueryWorkingSetEx` sobre views próprias (`own == true`) — evitando `PAGE_NOACCESS` que quebraria syscalls do kernel ou causaria deadlocks D3D12 em VEH —, exigindo no mínimo `VICTORY_SELECTIVE_BACK_LOOKS` (padrão 32) observações limpas em pelo menos `VICTORY_SELECTIVE_BACK_FRAMES` (padrão 16) frames distintos e tamanho mínimo `VICTORY_SELECTIVE_BACK_MIN_KB` (padrão 64 KiB) antes de promover um buffer card-resident não sobreposto a `GpuOnly`. Mantém sentinelas periódicas de working-set verificadas em `line()` e rebaixa imediatamente (`AlwaysCopyBack`) em caso de leitura CPU, escrita CPU, leitura por outra cópia/camada ou sobreposição de buffers. |
| `crates/victory-gpu/src/shadow.rs` | Adicionado campo `back_policy: Arc<AtomicU8>` em `Shadow`. Ponto único de skip em `Shadow::gpu_writes()` (mantendo `refresh()`, `run_deferred`, `card_before` e `relay_land` 100% íntegros inclusive durante alternância `=alt`). Registro em `lookup()` para buffers card-resident com detecção de sobreposição em `BUFFERS` (sem aninhamento de locks), desregistro em `Drop`, rebaixamento imediato em `copy_stale()` (escrita CPU real `*at != 0 && write > *at`) e em `register()` (novo buffer sobreposto). Removidos guards `#[cfg(feature = "diagnostics")]` das chamadas `backreads::*`. |
| `crates/victory-gpu/src/inplace.rs` | `back_own()` habilita automaticamente cópia via view própria quando `VICTORY_SELECTIVE_BACK` está ativo (a menos que `VICTORY_BACK_OWN_VIEW=0` seja definido explicitamente), eliminando a armadilha de ativar copy-back seletivo sem observação `own == true`. |
| `crates/victory-gpu/src/host.rs` | Removidos guards `#[cfg(feature = "diagnostics")]` das chamadas `backreads::reading_as`, `backreads::touched` e `backreads::line`, permitindo telemetria e sentinelas de `VICTORY_SELECTIVE_BACK` também em builds release padrão. |
| `crates/victory-gpu/src/framelog.rs` | Extraídos `select_fast_cpu_sets`, `select_slow_cpu_sets`, `slow_cores_min`, `slow_core_count` e `fast_core_count`. Reduzido o piso padrão de E-cores (`VICTORY_SLOW_CORES_MIN`) de `8` para **`4`**, tornando `VICTORY_DISK_CORES=slow` funcional no Intel i7-12700KF (8P/16T + 4E). |
| `crates/victory-hle/src/modules/dstorage.rs` | Adicionados `disk_cores_slow()` e `choose_worker_count(...)`. Quando `VICTORY_DISK_CORES=slow` está ativo em CPU híbrida com pelo menos `slow_cores_min()` E-cores, dimensiona o pool 1:1 ao número de E-cores (4 workers no i7-12700KF em vez de 20), evitando oversubscription 5:1 nos E-cores e preservando todos os 16 P-threads para render/recording/submit. Suporta override explícito via `VICTORY_DISK_WORKERS=<N>`. |
| `crates/victory-gpu/src/spread.rs` | Adicionado teste unitário validando o alargamento de grupos lotados para os 4 E-cores na topologia 8P/16T + 4E do i7-12700KF. |
| `crates/victory-gpu/src/lib.rs` | Re-exportados `BackObservation`, `BackPolicy`, `SelectiveDecision`, `ABSENT_EVENT_ONLY`, `absent_note_valid`, `parse_absent_ms` e `title_memory_committed`. |

---

## 3. Variáveis de Ambiente e Configurações Introduzidas / Alteradas

Todas as otimizações permanecem **opt-in (desligadas por padrão)** para preservar o comportamento baseline até a consolidação da Fase 6:

| Variável | Padrão | Valores / Comportamento |
|----------|--------|-------------------------|
| `VICTORY_ABSENT_ONCE` | desligado | `1` ou `event`: cache de blocos não mapeados invalidado por eventos de mapeamento/commit (`title_memory_remapped`, `title_memory_committed`, `title_memory_written`); `alt`: alterna 20s ligado / 20s desligado. |
| `VICTORY_ABSENT_MS` | `event` (`ABSENT_EVENT_ONLY`) | `0` ou `event`: sem expiração por relógio; inteiro `1..=60000`: fallback opcional por TTL em ms. |
| `VICTORY_SELECTIVE_BACK` | desligado | `1`: pula copy-back de buffers card-resident comprovadamente `GpuOnly`; `alt`: alterna 20s ligado / 20s desligado para medição A/B na mesma cena. |
| `VICTORY_SELECTIVE_BACK_MIN_KB` | `64` | Tamanho mínimo (KiB, clamp `4..=1048576`) de buffer elegível para copy-back seletivo. Buffers pequenos (contadores/fences) permanecem sempre em `AlwaysCopyBack`. |
| `VICTORY_SELECTIVE_BACK_LOOKS` | `32` | Número mínimo de observações `own == true` limpas antes da promoção a `GpuOnly` (clamp `4..=1024`). |
| `VICTORY_SELECTIVE_BACK_FRAMES` | `16` | Número mínimo de frames distintos com observações limpas antes da promoção (clamp `2..=256`). |
| `VICTORY_SLOW_CORES_MIN` | `4` | Mínimo de E-cores exigido para `keep_on_slow_cores` e dimensionamento 1:1 de workers DirectStorage (antes era fixo em 8). |
| `VICTORY_DISK_CORES` | desligado | `slow`: mantém os workers do DirectStorage nos E-cores e dimensiona o pool 1:1 (4 workers no i7-12700KF). |
| `VICTORY_DISK_WORKERS` | automático | Override explícito do número de workers do DirectStorage (clamp `1..=total_logical`). |

### Conjunto Recomendado para Validação no PC Alvo (i7-12700KF + RTX 4070 12 GB)

Sobre a base validada do Run 279 (`victory.toml` configurado localmente fora do repositório):
```powershell
$env:VICTORY_ABSENT_ONCE="1"
$env:VICTORY_SELECTIVE_BACK="alt"     # use "alt" para A/B 20s ou "1" contínuo
$env:VICTORY_DISK_CORES="slow"        # 4 workers nos 4 E-cores do i7-12700KF
```

---

## 4. Testes Adicionados em `/tests` e Crates Afetados

Foram adicionados **10 novos testes automatizados** (3 de integração em `/tests` + 7 unitários nos crates):

### Suíte de Integração Raiz (`tests/phase2_submit_and_threads.rs`, pacote `victory-tests`)
1. `absent_event_cache_policy_and_xmem_commit_round_trip` — valida `parse_absent_ms`, `absent_note_valid` (modos event-only, TTL e desabilitado) e ciclo real `XMemVirtualAlloc` (`MEM_RESERVE` → `MEM_COMMIT` → `title_memory_committed` → `VirtualFree`).
2. `selective_copy_back_state_machine_promotes_and_demotes_safely` — valida que observações `Unverified` não promovem, que a promoção exige tanto `clean_looks` quanto `clean_frames` distintos, que `ExternalTouch` fixa `AlwaysCopyBack` imediatamente e que `demote()` é permanente.
3. `i7_12700kf_hybrid_core_selection_and_dstorage_worker_sizing` — valida a seleção de P-cores (16) e E-cores (4) na topologia do i7-12700KF (comprovando que o piso 4 aceita e o piso antigo 8 rejeitava), o dimensionamento 1:1 de `choose_worker_count` (4 workers em `slow`, 20 no padrão, override explícito) e a consulta real à CPU da máquina (`fast_core_count() >= 1`).

### Testes Unitários nos Crates
- `crates/victory-gpu/src/watch.rs`:
  - `parse_absent_ms_and_note_validity_cover_event_and_ttl_modes`
  - `event_only_absent_blocks_persist_until_commit_without_polluting_viewed` (seção real `SEC_RESERVE` do Windows comprovando persistência da nota ausente até `title_memory_committed` e ausência de poluição em `g.viewed`).
- `crates/victory-gpu/src/backreads.rs`:
  - `selective_decision_promotes_only_after_clean_own_looks_and_frames`
  - `selective_decision_pins_permanently_on_external_touch_or_demotion`
- `crates/victory-gpu/src/framelog.rs`:
  - `hybrid_cpu_set_selection_handles_i7_12700kf_i7_14700kf_and_homogeneous`
- `crates/victory-gpu/src/spread.rs`:
  - `i7_12700kf_topology_widens_crowded_groups_onto_four_e_cores`
- `crates/victory-hle/src/modules/dstorage.rs`:
  - `worker_count_scales_for_i7_12700kf_slow_cores_and_env_overrides`

### Como Executar
```powershell
cargo test -p victory-tests --test phase2_submit_and_threads --locked
cargo test --workspace --locked
```

---

## 5. Resultados de Verificação e Métricas

- **Status:** `Partially verified` (100% verificado em compilação, Clippy, asset policy e suíte automatizada de testes; medição empírica de FPS/frame time em gameplay ao vivo pendente).
- **Verificações executadas:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: **passou (0 warnings)**.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: **passou (0 warnings)**.
  - `cargo test --workspace --locked`: **612 passed, 0 failed, 12 ignored** (+10 novos testes sobre o baseline de 602 da Fase 1).
  - `cargo xtask policy`: verificado limpo, respeitando integralmente `docs/asset-policy.md`.

---

## 6. Incertezas e Limitações (`[INCERTEZA]`)

- `[INCERTEZA]` O ganho exato em milissegundos por frame na thread de submissão e no barramento PCIe com `VICTORY_ABSENT_ONCE=1`, `VICTORY_SELECTIVE_BACK=1|alt` e `VICTORY_DISK_CORES=slow` ainda não foi medido em execução real do título no PC alvo (`i7-12700KF + RTX 4070 12 GB`).
- `[INCERTEZA]` Caso o título possua algum buffer card-resident >= 64 KiB que só seja lido pela CPU raramente (após mais de 16 frames e 32 escritas GPU), a primeira leitura após promoção a `GpuOnly` será detectada pela sentinela de working-set no ciclo seguinte de `line()`, rebaixando o buffer permanentemente para `AlwaysCopyBack`, mas aquele único frame de transição pode ler o valor anterior antes do rebaixamento. O modo `VICTORY_SELECTIVE_BACK=alt` deve ser usado na primeira validação visual em gameplay para confirmar 0 regressões visuais ou de lógica.
- `[INCERTEZA]` Para buffers do título que usam memória privada write-watched (não mapeada via seções de `xmem`), `put_back_own` retorna `false` (`BackObservation::Unverified`), portanto permanecem conservadoramente em `AlwaysCopyBack` nesta fase.
