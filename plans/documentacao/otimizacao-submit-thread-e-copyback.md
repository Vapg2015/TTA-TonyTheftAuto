# Fase 2 — Otimização da Thread de Submissão, Copy-Back Seletivo por Página (64 KiB) e Afinidade de Threads (Intel i7-12700KF)

> **Data:** 2026-11-26  
> **Escopo:** Cache de blocos ausentes orientado a eventos (`VICTORY_ABSENT_ONCE`), copy-back adaptativo seletivo por página de 64 KiB (`VICTORY_SELECTIVE_BACK`), e ajuste de afinidade híbrida e pool de DirectStorage para CPUs Alder Lake 8P+4E (Intel Core i7-12700KF).  
> **Hardware alvo:** Intel Core i7-12700KF (8 P-cores / 16 threads + 4 E-cores = 20 processadores lógicos) | NVIDIA RTX 4070 12 GB | 32 GB RAM | SSD 1 TB.

---

## 1. Contexto e Motivação

Com a estabilidade de lifetimes da GPU e da VRAM de 12 GB endurecida na Fase 1, o principal gargalo de frame rate identificado nos logs de referência (Runs 274–279) e confirmado no teste ao vivo de 18,4 minutos no PC alvo passou a ser a **thread de submissão na CPU** (**96,3 ms/frame** em mundo 3D estável, deixando a RTX 4070 ociosa **40,6 ms/frame**):

1. **Consultas repetitivas `VirtualQuery` sobre blocos não mapeados (`VICTORY_ABSENT_ONCE`):** Em áreas abertas, a thread de submissão realizava ~690.000 chamadas `VirtualQuery` em 20 segundos (~44 ms/frame) para blocos já conhecidos como ausentes porque o TTL fixo de `100 ms` expirava dentro de frames longos, e `protect_here` não gravava a verificação inicial em `g.verified`.
2. **Copy-back massivo de páginas nunca lidas pela CPU (`VICTORY_SELECTIVE_BACK`):** No teste ao vivo de 18,4 minutos no PC alvo, o copy-back consumiu **45,4 ms/frame (60,3 MB/frame; picos de 102 MB/frame)**, com **75.732 MB** gravados via `VICTORY_BACK_OWN_VIEW=1` (0 inconsistências). A primeira versão (v1, por buffer inteiro) mostrou `promoted=0` no teste real porque o título aloca sub-buffers e dados CPU-written dentro dos mesmos heaps compartilhados de **24 a 174 MiB** (disparando os bloqueios de sobreposição e escrita CPU no nível do buffer inteiro). A evolução para **granularidade de página de 64 KiB** (alinhada diretamente às peças do `CARD_COMPARE`) isola páginas GPU-only dentro dos heaps grandes, pulando tanto o DMA PCIe quanto o merge na CPU.
3. **Subaproveitamento e contenção de E-cores no Intel i7-12700KF:** Em `framelog.rs`, `keep_on_slow_cores` exigia `slow.len() >= 8` (pensado para o i7-14700KF de 12 E-cores), fazendo `VICTORY_DISK_CORES=slow` falhar silenciosamente no i7-12700KF (4 E-cores), enquanto `dstorage.rs` criava 20 workers.

---

## 2. Arquivos e Módulos Alterados

| Arquivo | Alteração e Decisão Arquitetural |
|---------|------------------------------------|
| `crates/victory-gpu/src/watch.rs` | Introduzidos `ABSENT_EVENT_ONLY` (`u64::MAX`), `parse_absent_ms`, `absent_note_valid` e `title_memory_committed(at, len)`. `VICTORY_ABSENT_ONCE=1\|event` opera orientado a eventos (com `VICTORY_ABSENT_MS=1..=60000` opcional). `protect_here` já registra `g.verified`; `writing()` e `title_memory_written()` limpam `g.absent`/`g.verified`; `title_memory_committed` invalida `absent`/`verified` sem tocar `g.viewed`. Adicionados `real_written` / `last_real_write(page)` (separando escritas reais da CPU/kernel de `wrote_own`), `g.opened` / `guard_at_parts` (separando a 1ª proteção de guard e aliases de faults reais em `on_write`) e `writing_own_fallback(at, len)` (fallback de copy-back via `write_mapped` sem marcar escrita da CPU). Removido `#[cfg(feature = "diagnostics")]` de `stamp()` e `backreads::remapped()`. |
| `crates/victory-hle/src/modules/xmem.rs` | Em `XMemVirtualAlloc`, todo commit bem-sucedido (`kind & MEM_COMMIT != 0`) notifica `victory_gpu::title_memory_committed(at as usize, size)`. |
| `crates/victory-gpu/src/backreads.rs` | Liberado em todos os builds Windows. Implementados `SelectiveDecision` (`BackPolicy::Observing`, `BackPolicy::GpuOnly`, `BackPolicy::AlwaysCopyBack`) e o coordenador determinístico por página de 64 KiB `SelectivePageMap` (com `started_stamp`/`promoted_stamp` e `on_copy_stale`), acompanhado pelo mapa read-mostly `GPU_ONLY: RwLock<HashMap<usize, u64>>` (`page -> owner_copy_id`) acessível via `skip_guard()`. Utiliza `VirtualUnlock` + `QueryWorkingSetEx` sobre views próprias (`own == true`, exigindo 0 de N páginas de 4 KiB tocadas; `UNDER` sem alterações fica `Unverified` em vez de fixar `AlwaysCopyBack`). Mantém sentinelas periódicas em lotes de até 512 páginas em `line()` com rebuild atômico do bitmap `TRACKED`, faz re-trim automático nas transições `off -> ON` de `VICTORY_SELECTIVE_BACK=alt` (`RETRIM_NEEDED`), expõe telemetria granular de observação/pin (`SELECTIVE_DIAG`) e rebaixa imediatamente uma página em `CpuRead`, `CpuWrite`, `UnderWrite`, `LayerRead` ou `Overlap` sem afetar páginas vizinhas do mesmo heap. |
| `crates/victory-gpu/src/host.rs` | Em `relay_card_back` e `relay_card_inflight`, consulta `backreads::skip_guard()` uma única vez por lote; peças de 64 KiB cujo `title_page` pertence ao `owner_copy_id` em `GpuOnly` pulam totalmente o `CopyBufferRegion` (DMA PCIe / `queue2`) e o `card_merge_relay` na CPU (mantendo os hashes em `card.before` atualizados pelo `CARD_COMPARE` modo 2 na GPU). Peças com conflito de dono (`owner != r.shadow.id()`) disparam rebaixamento `Overlap` após soltar o read guard. Removidos guards `#[cfg(feature = "diagnostics")]` das chamadas `backreads::*`. |
| `crates/victory-gpu/src/shadow.rs` | Adicionado `Shadow::title_page(offset)`. Passado parâmetro `carded` para `backreads::stored(...)` (`true` em `card_merge_relay`, `false` em `relay_merge`). `copy_stale()` chama `backreads::on_copy_stale(page, self.id, *at, write, real_write)` e força cópia completa (`copy_with_mode(..., force_full)`) se uma página `GpuOnly` for rebaixada (garantindo coerência mesmo com `VICTORY_COPY_CHANGED=1`). `merge_under_writes()` só rebaixa quando `!runs.is_empty()` (`DemoteReason::UnderWrite`); os 4 fallbacks de copy-back (`write_mapped`) usam `watch::writing_own_fallback`; `lookup()` e `loose()` rebaixam apenas páginas sobrepostas de outros donos via `demote_pages_in_range(...)`; `Drop` remove páginas do dono em `unregister_copy(self.id)`. |
| `crates/victory-gpu/src/inplace.rs` | `back_own()` habilita automaticamente cópia via view própria quando `VICTORY_SELECTIVE_BACK` está ativo (a menos que `VICTORY_BACK_OWN_VIEW=0` seja definido explicitamente). |
| `crates/victory-gpu/src/framelog.rs` | Extraídos `select_fast_cpu_sets`, `select_slow_cpu_sets`, `slow_cores_min`, `slow_core_count` e `fast_core_count`. Piso padrão `VICTORY_SLOW_CORES_MIN` reduzido de `8` para **`4`** para CPUs Intel Alder Lake 8P+4E (i7-12700KF). |
| `crates/victory-hle/src/modules/dstorage.rs` | Adicionados `disk_cores_slow()` e `choose_worker_count(...)`, escalando o pool DirectStorage 1:1 para os E-cores (`4` workers no i7-12700KF com `VICTORY_DISK_CORES=slow`, ou override via `VICTORY_DISK_WORKERS=<N>`). |
| `crates/victory-gpu/src/spread.rs` | Adicionado teste unitário para a topologia 8P/16T + 4E do i7-12700KF. |
| `crates/victory-gpu/src/lib.rs` | Re-exportados `BackObservation`, `BackPolicy`, `PageTransition`, `SelectiveDecision`, `SelectivePageMap`, `ABSENT_EVENT_ONLY`, `absent_note_valid`, `parse_absent_ms` e `title_memory_committed`. |

---

## 3. Variáveis de Ambiente e Configurações Introduzidas / Alteradas

Todas as otimizações permanecem **opt-in (desligadas por padrão)** até a consolidação da Fase 6:

| Variável | Padrão | Valores / Comportamento |
|----------|--------|-------------------------|
| `VICTORY_ABSENT_ONCE` | desligado | `1` ou `event`: cache de blocos não mapeados invalidado por eventos de mapeamento/commit; `alt`: alterna 20s ligado / 20s desligado. |
| `VICTORY_ABSENT_MS` | `event` (`ABSENT_EVENT_ONLY`) | `0` ou `event`: sem expiração por relógio; inteiro `1..=60000`: fallback opcional por TTL em ms. |
| `VICTORY_SELECTIVE_BACK` | desligado | `1`: pula fetch PCIe e merge CPU de páginas de 64 KiB comprovadamente `GpuOnly` em buffers card-resident; `alt`: alterna 20s ligado / 20s desligado para medição A/B na mesma cena. |
| `VICTORY_SELECTIVE_BACK_MIN_KB` | `64` | Tamanho mínimo (KiB, clamp `4..=1048576`) do buffer card-resident cujas páginas de 64 KiB são elegíveis. Buffers pequenos (< 64 KiB) permanecem sempre em `AlwaysCopyBack`. |
| `VICTORY_SELECTIVE_BACK_LOOKS` | `32` | Número mínimo de observações `own == true` limpas (0 páginas de 4 KiB tocadas) antes da promoção a `GpuOnly` (clamp `4..=1024`). |
| `VICTORY_SELECTIVE_BACK_FRAMES` | `16` | Número mínimo de frames distintos com observações limpas antes da promoção (clamp `2..=256`). |
| `VICTORY_SLOW_CORES_MIN` | `4` | Mínimo de E-cores exigido para `keep_on_slow_cores` e dimensionamento 1:1 de workers DirectStorage. |
| `VICTORY_DISK_CORES` | desligado | `slow`: fixa os workers DirectStorage nos E-cores e dimensiona o pool 1:1 (4 workers no i7-12700KF). |
| `VICTORY_DISK_WORKERS` | automático | Override explícito do número de workers DirectStorage (clamp `1..=total_logical`). |

---

## 4. Testes Adicionados em `/tests` e Crates Afetados

Foram adicionados **16 novos testes automatizados** na Fase 2 (4 de integração em `/tests` + 12 unitários nos crates):

### Suíte de Integração Raiz (`tests/phase2_submit_and_threads.rs`, pacote `victory-tests`)
1. `absent_event_cache_policy_and_xmem_commit_round_trip` — valida `parse_absent_ms`, `absent_note_valid` e o ciclo real `XMemVirtualAlloc` (`MEM_RESERVE` → `MEM_COMMIT` → `title_memory_committed` → `VirtualFree`).
2. `selective_copy_back_state_machine_promotes_and_demotes_safely` — valida a máquina de estados `SelectiveDecision`.
3. `selective_page_map_promotes_gpu_private_pages_inside_shared_174mib_heap` — reproduz o layout real de um heap compartilhado de 174 MiB com páginas GPU-only, páginas escritas pela CPU e sub-buffers sobrepostos, provando isolamento por página de 64 KiB, rebaixamento seletivo em sobreposição/escrita CPU e limpeza em remapeamento.
4. `i7_12700kf_hybrid_core_selection_and_dstorage_worker_sizing` — valida a topologia 16P+4E do i7-12700KF, o piso `min_slow = 4`, `choose_worker_count` e a consulta real à CPU da máquina.

### Testes Unitários nos Crates
- `crates/victory-gpu/src/watch.rs`: `parse_absent_ms_and_note_validity_cover_event_and_ttl_modes`, `event_only_absent_blocks_persist_until_commit_without_polluting_viewed`, `last_real_write_ignores_repeated_put_back_own_and_tracks_real_writes`, `first_time_guarding_does_not_report_real_write_until_fault_or_open`.
- `crates/victory-gpu/src/backreads.rs`: `selective_decision_promotes_only_after_clean_own_looks_and_frames`, `selective_decision_pins_permanently_on_external_touch_or_demotion`, `selective_page_map_isolates_pages_inside_shared_heap_and_handles_overlap_and_remap`, `classify_observation_keeps_zero_change_under_neutral_and_pins_external_touches`, `on_copy_stale_ignores_pre_observing_writes_and_demotes_post_writes`.
- `crates/victory-gpu/src/framelog.rs`: `hybrid_cpu_set_selection_handles_i7_12700kf_i7_14700kf_and_homogeneous`.
- `crates/victory-gpu/src/spread.rs`: `i7_12700kf_topology_widens_crowded_groups_onto_four_e_cores`.
- `crates/victory-hle/src/modules/dstorage.rs`: `worker_count_scales_for_i7_12700kf_slow_cores_and_env_overrides`.

---

## 5. Resultados de Verificação e Métricas Reais no PC Alvo (5 Execuções Ao Vivo)

- **Status:** **Concluída e verificada ao vivo** (`VICTORY_ABSENT_ONCE=1|event` e afinidade/DirectStorage i7-12700KF validados com 0 erros e 0 artefatos; `VICTORY_SELECTIVE_BACK` mantido **opt-in / experimental**, desligado por padrão, com diagnóstico completo de comportamento em gameplay).
- **Verificação automatizada:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: **passou (0 warnings)**.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: **passou (0 warnings)**.
  - `cargo test --workspace --locked`: **618 passed, 0 failed, 12 ignored** (+16 testes sobre o baseline de 602 da Fase 1).
  - `cargo build --profile diag -p victory --features diagnostics --locked`: **compilado sem avisos**.
  - `cargo xtask policy`: **limpo (200 files ok)**.
- **Pilares 100% validados ao vivo (5 sessões, ~35+ min totais no i7-12700KF + RTX 4070 12 GB + 32 GB RAM):**
  - **Estabilidade (Fase 1 validada ao vivo em todas as sessões):** **0 erros**, **0 panics**, **0 eventos de driver**, **0 crashes / `device removed`**; na sessão longa de 18,4 min: **138.353** texturas criadas, **124.836** descartadas (**31.128 MB**), **2.432** read-backs `texback`, VRAM estável em **9.708 / 10.873 MB**.
  - **`VICTORY_ABSENT_ONCE=1`:** **0** perguntas redundantes ao Windows contra **98,6 milhões+** de acertos acumulados no cache nas sessões medidas (42.487.285 na sessão 1, 21.190.950 na sessão 2, 15.578.119 na sessão 4, 19.407.583 na sessão 5 — **100,00% de hit rate**, zero regressões visuais).
  - **Afinidade i7-12700KF + `VICTORY_DISK_CORES=slow`:** `workers=4 total_logical=20 slow_cores=4 ok=true`; vazamento para E-cores **0,00%** em todas as sessões (sessão 1: render **0/925**, submit **0/10.051**, recording **0/98.383**; sessão 5: render **0/58**, submit **0/332**, recording **0/3.755**).
  - **Baseline 3D estável (`>= 2.500 draws`, sem espera de PSO):** frame médio **121–128 ms (~7,8–8,3 FPS)** a **4.800–7.500 draws/frame**; thread de submissão **96–101 ms** (copy-back **35–45 ms / 50–60 MB**, copies **43–48 ms / 104–122 MB**); GPU ociosa **31–41 ms/frame** (`send-and-hash` 23,5–29 ms, `compare` 6,2–7,5 ms, listas do título 41–56 ms).
  - **Streaming / Frames longos (473 frames, base para Fase 3):** frame médio **358,2 ms**, `remapping` médio **154,1 ms** (**630 chamadas/frame**, pico **3.377,7 ms / 54.857 chamadas**), refresh de texturas médio **26,1 ms** (pico **249,5 ms**).
- **Diagnóstico empírico de `VICTORY_SELECTIVE_BACK` (execuções 2–5, com `VICTORY_BACK_READS=1`):**
  - Após corrigir falsos positivos de `merge_under_writes`, corrida de carimbo `own_written`, 1ª proteção de guard e fallback `writing_own_fallback`, os *pins* falsos de `stale_w` caíram de **2.317 → 29 (-98,7%)** e **420 páginas de 64 KiB** foram promovidas a `GpuOnly` (`16.129` observações limpas; apenas `17` leituras reais da CPU em todo o teste).
  - Porém **411 das 420 páginas promovidas** foram rebaixadas por `demoted(layer=411)` — combinando fallbacks `write_mapped` (`store=true`) durante a metade `off` do `=alt` com **criação dinâmica de views sobrepostas (`REFRESH_OTHER` / cópias `EXACT`) e leituras de texturas durante transições de cena**, o que também causou um **leve artefato visual transitório durante uma transição de cena** (enquanto pulava até 18,6 peças / 1,2 MB/frame).
  - **Causa raiz do artefato transitório:** ao pular o copy-back em `GpuOnly`, o hash `card.before` na GPU já avança para o conteúdo novo enquanto a RAM do título permanece no estado anterior; se uma nova view sobreposta ou leitura direta em `texture.rs` acessar aquela página durante a transição, lê bytes defasados naquele frame antes de um flush síncrono VRAM→RAM.
  - **Descoberta arquitetural chave (`VICTORY_BACK_READS=1`):** dos ~50,4 MB/frame totais de copy-back em mundo 3D, **~49% (~24,5 MB/frame)** residem em buffers privados `MEM_WRITE_WATCH` (`own == false`, liderados por um único heap privado de 90 MiB responsável por ~39% de todo o copy-back, com `0` `REFRESH_OTHER` e `0` `TITLE_COPY`), onde `NtWriteVirtualMemory` seta o dirty bit do kernel e gera um loop de **~31,5 MB/frame** de re-upload + re-hash desnecessário no frame seguinte.

---

## 6. Incertezas, Limitações e Trabalhos Futuros (`[INCERTEZA]`)

- **`VICTORY_SELECTIVE_BACK` permanece desligado por padrão (opt-in / experimental):** para torná-lo seguro contra transições de cena com 0 artefatos no futuro, será necessário (1) conectar `texture.rs` (`Staging::refresh_now`) a `backreads::touched`, (2) ignorar `store=true` do próprio `MERGE` durante `=alt off` e (3) executar flush síncrono VRAM→RAM da página `GpuOnly` antes que outra cópia sobreposta/textura a leia.
- `[INCERTEZA]` **Oportunidade futura de alto impacto em memória privada (`MEM_WRITE_WATCH`):** suportar grandes alocações GPU privadas via section handle (permitindo `put_back_own` sem sujar o write-watch do kernel) tem potencial de eliminar ~31,5 MB/frame de re-uploads redundantes e reduzir tanto `copies` na CPU quanto `send-and-hash` na GPU com 100% de coerência, sem risco de artefatos especulativos — a avaliar em fase posterior após Fase 3 e Fase 4.
