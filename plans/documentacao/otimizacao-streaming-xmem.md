# Fase 3 — Eliminação de Stutters de Streaming em `xmem::map_alias`, Views Persistentes e Orçamento de Upload de Texturas

> **Data:** 2026-11-26  
> **Hardware Alvo:** Intel Core i7-12700KF (8P/16T + 4E = 20 threads) | NVIDIA RTX 4070 12 GB | 32 GB RAM | SSD 1 TB  
> **Escopo:** `crates/victory-hle/src/modules/{xmem.rs, d3d12x.rs}`, `crates/victory-gpu/src/{inplace.rs, watch.rs, backreads.rs, resource.rs, queue.rs, draw.rs, lib.rs}`, `tests/phase3_streaming_and_xmem.rs`

---

## 1. Diagnóstico do Gargalo Medido no PC Alvo (Baseline da Fase 2)

Nas sessões reais da Fase 2 com cache de shaders e biblioteca de pipelines D3D12 aquecidos (0 compilações em tempo de execução), os travamentos (*stutters*) durante movimentação de câmera e transição de cena dominaram a experiência:

- **Frames longos em mundo 3D:** 157–160 frames acima de 250 ms em sessões curtas, com duração média de **420–473 ms** (picos > 2.000 ms).
- **Remapeamento de páginas físicas (`CopyPageMappingsBatchX` → `xmem::map_alias`):** média de **198–243 ms** nos frames longos e pico de **2.043 ms** (chegando a **4.229 ms** em carga pesada) — mesmo em frames com `DiskReads = 0`.
- **Rajadas de escrita DirectStorage (`write_physical` / `page_window`):** até **3.710–4.406 leituras/frame** distribuídas nos 4 workers E-core (até **9.408 worker ms** acumulados), disputando o lock do espaço de endereçamento do processo.
- **Picos de upload de texturas (`heap_textures`):** até **185–229 ms** em um único frame de mundo 3D por orçamento de tempo não cumulativo entre passes de um mesmo frame e multiplicador 3× (`750 ms`) no backlog.

### Causas-Raiz Encontradas no Código

1. **Rastreamento $O(N)$ de páginas compartilhadas em `xmem.rs` e `inplace.rs`:**
   - Na inicialização, o título mapeia uma mesma página física nula/em branco em **54.855+** endereços do heap tiled via `CopyPageMappingsBatchX` (`r.kind == 1`).
   - Tanto `xmem::Physical::shown` quanto `inplace::Views::pages` armazenavam `Vec<usize>`. Cada desmapeamento/remapeamento executava duas varreduras lineares `Vec::retain` sobre ~54.855 elementos sob `PHYSICAL.lock()`, `VIEWS.lock()` e `MAPPING.write()`.
   - Além disso, `inplace::pages_of()` e `inplace::write_own()` clonavam todos os 54.855 endereços (~438 KiB por chamada) **antes** de checar `len > MANY_VIEWS (64)`.
2. **Contenção de TLB e `AddressCreationLock` nos workers DirectStorage:**
   - Cada leitura de página física em `xmem::write_physical` / `page_window` executava `MapViewOfFile` + `VirtualAlloc(MEM_COMMIT)` + `UnmapViewOfFile` (disparando IPIs de TLB shootdown nos 20 núcleos lógicos do i7-12700KF e contendendo diretamente com `MapViewOfFile3`/`UnmapViewOfFile2` na thread de renderização).
3. **Por que a tentativa anterior de coalescência em `xmem::map_alias` corrompeu rostos (pretos/vermelhos) e degradou desempenho:**
   - `UnmapViewOfFile2(..., MEM_PRESERVE_PLACEHOLDER)` devolve placeholders individuais separados; chamar `VirtualFree(..., MEM_PRESERVE_PLACEHOLDER)` + `MapViewOfFile3` sobre múltiplos placeholders adjacentes falha com `ERROR_INVALID_ADDRESS` (487) sem `MEM_COALESCE_PLACEHOLDERS`, e `copy_page_mappings` apenas registrava aviso único (`ONCE.call_once`) retornando `S_OK`, deixando páginas de textura silenciosamente não mapeadas.
   - Coalescer por proximidade virtual sem verificar continuidade física (`Arc::ptr_eq(&first.section, &next.section) && next.index == first.index + k`) mapeia fatias físicas incorretas.
   - Chamar `map_alias` página a página sobre um range contíguo dentro de uma view multi-página causava divisão/remapeamento $O(K^2)$ dos prefixos/sufixos e emitia `title_memory_remapped` duas vezes por página.
4. **Orçamento de upload de texturas em `draw.rs::heap_textures`:**
   - O orçamento em bytes (`SPENT`) era cumulativo por frame, mas o limite de tempo (`span`) era verificado apenas por chamada individual (`began.elapsed() > span`), permitindo múltiplos passes ou bursts 3× (750 ms) no meio do gameplay 3D.

---

## 2. Soluções Implementadas

### 2.1. Rastreamento $O(1)$ de Aliases de Páginas Físicas (`inplace.rs`, `watch.rs`, `backreads.rs`, `xmem.rs`)
- Substituído `Vec<usize>` por `HashSet<usize>` em `xmem::Physical::shown` e `inplace::Views::pages`, reduzindo a remoção de endereços de páginas compartilhadas de $O(54.855)$ para $O(1)$.
- Substituído `inplace::pages_of()` por `inplace::pages_of_bounded(page, max) -> Option<Vec<usize>>`: quando `shown.len() > max`, retorna `None` imediatamente sem alocar ou clonar o conjunto inteiro.
- Corrigido `inplace::write_own()` para verificar `shown_set.len() > MANY_VIEWS` antes de materializar o `Vec<usize>`.

### 2.2. Views Persistentes por Seção e Bitmap de Commit (`xmem.rs`)
- Adicionado em `xmem::Section`:
  - `persistent: OnceLock<Option<usize>>`: mapeia a seção `SEC_RESERVE` uma única vez sob demanda (`MapViewOfFile(..., 0, 0, 0)`), consumindo zero RAM/commit físico até cada página de 64 KiB ser confirmada; desmapeada no `Drop`. Escape hatch: `VICTORY_XMEM_PERSISTENT_VIEW=0`.
  - `committed: Vec<AtomicU64>`: bitmap atômico por página de 64 KiB evitando chamadas redundantes a `VirtualAlloc(MEM_COMMIT)`.
- Criado `WindowBacking` (`Persistent` com fallback `Temp(View)`) usado por `write_physical` e `page_window`, eliminando milhares de pares `MapViewOfFile`/`UnmapViewOfFile` e TLB shootdowns por frame nos workers DirectStorage.
- Verificado empiricamente no Windows 11 (`sec_reserve_cross_view_commit_and_persistent_view_are_coherent`): o commit em uma seção `SEC_RESERVE` atua no nível das prototype PTEs da seção, de modo que views subsequentes da mesma página já reportam `MEM_COMMIT` + `PAGE_READWRITE` no `VirtualQuery` e aceitam `VirtualProtect(..., PAGE_READONLY)` para os guards de `watch.rs`.

### 2.3. Execução em Lote de `CopyPageMappingsBatchX` com `MEM_COALESCE_PLACEHOLDERS` (`resource.rs`, `queue.rs`, `d3d12x.rs`, `xmem.rs`)
- Introduzido `victory_gpu::resource::AliasOp` (`Map`, `Repeat`, `Unmap`) e o callback em lote `use_page_mapper_batch` conectado em `d3d12x.rs` a `xmem::map_alias_batch`.
- `queue::copy_page_mappings` acumula todas as operações dos batches/ranges e invoca `map_alias_batch(&ops)` uma única vez.
- `xmem::map_alias_batch` (e o helper determinístico `map_alias_batch_coalesced`):
  - Processa em blocos de até `BATCH_CHUNK_PAGES = 64` páginas sob um único par de locks `PHYSICAL.lock()` + `title_memory_remapping()` (reduzindo centenas de aquisições de lock em ~80% enquanto limita a duração de `MAPPING.write()` a poucos ms).
  - Resolve dependências encadeadas dentro do bloco (`overlay`), deduplica múltiplas escritas ao mesmo destino (*last writer wins*) e pula apenas *no-ops* `None -> None` (nunca pula `Some(slice)` para garantir que `title_memory_remapped` atualize texturas quando páginas são reusadas).
  - Em modo padrão (`coalesce = false`, 1 página/view), executa `unmap_span` + `map_inner` página a página imediatamente em sequência (janela de página desmapeada de ~20 µs, com caminho rápido `exact_single` que pula `VirtualQuery`/`VirtualFree` em placeholders exatos de 64 KiB).
  - Emite `title_memory_remapped` sempre **após** `MapViewOfFile3` + `commit` (e imediatamente antes de `title_memory_view`), tanto em remapeamentos normais quanto em prefixo/sufixo de `unmap_span`, evitando que `VICTORY_ABSENT_ONCE=1` (`ABSENT_EVENT_ONLY`) marque uma página recém-mapeada como ausente de forma persistente.
  - Implementado `prepare_placeholder(base, len)` usando `VirtualQuery` + `MEM_PRESERVE_PLACEHOLDER` + `MEM_COALESCE_PLACEHOLDERS` (`0x0000_0001`), mantendo a coalescência multi-página atrás do switch experimental **`VICTORY_REMAP_COALESCE=1|alt`** (desligado por padrão após o teste A/B comprovar que é mais lenta e expõe corrida de unmap de páginas vizinhas).

### 2.4. Orçamento Cumulativo e Suavização de Upload de Texturas (`draw.rs`, `lib.rs`)
- Adicionado acumulador por frame `SPENT_US: AtomicU64` em `heap_textures` para que múltiplos passes não-early/não-bake compartilhem um único orçamento de tempo por frame (preservando os orçamentos dedicados de `early_textures` e passes de bake).
- Adicionado switch opt-in **`VICTORY_TEXTURE_SMOOTH_MS=<ms>`** e função pura `victory_gpu::texture_stage_budget`:
  - Preserva **sempre** o orçamento `3×` de catchup (`750 ms` / `3×` MB) em backlogs de entrada de cena (`catchup && due_len >= 1024`) para que paredes e personagens carreguem texturas rapidamente sem ficar pretos.
  - Em streaming incremental estável (`due_len < 1024`) durante gameplay 3D (`recent_draws >= 256`), permite limitar o tempo acumulado de upload por frame a `smooth_ms`.

---

## 3. Variáveis de Ambiente da Fase 3

| Variável | Valores | Padrão | Comportamento |
|----------|---------|--------|---------------|
| `VICTORY_XMEM_PERSISTENT_VIEW` | `1` / `0` | `1` (ativo) | Reutiliza uma view persistente por seção `SEC_RESERVE` em `write_physical`/`page_window` (DirectStorage). `0` volta para views temporárias por leitura. |
| `VICTORY_REMAP_COALESCE` | `0` / `1` / `alt` | `0` (desligado — experimental) | Coalesce runs fisicamente contínuos em `map_alias_batch` usando `MEM_COALESCE_PLACEHOLDERS`. Empiricamente mais lento que 1 pág/view + `exact_single` no PC alvo e sujeito a desmapear temporariamente texturas vizinhas sob `VICTORY_TEXTURE_NO_WAIT=1`. |
| `VICTORY_TEXTURE_SMOOTH_MS` | `<ms>` | unset (desligado) | Limita o orçamento cumulativo por frame de `heap_textures` apenas em streaming incremental (`due_len < 1024`, `>= 256` draws), preservando o catchup `3×` em backlogs (`>= 1024`). |

---

## 4. Resultados Empíricos ao Vivo (i7-12700KF + RTX 4070 12 GB)

Executadas **2 sessões reais (~17,5 min totais, 0 crashes, 0 panics, 0 perdas de dispositivo)** comparadas diretamente ao baseline da Fase 2 (`pages4` / `pages5`):

| Métrica (mundo 3D, `>= 500` draws) | Fase 2 (`pages4` / `pages5`) | Fase 3 Rodada 1 (`COALESCE=OFF` / `ON`, `SMOOTH=24`) | Fase 3 Rodada 2 (`COALESCE=0`, pós-fix remap & backlog) |
|---|---:|---:|---:|
| **Frames longos (média)** | 472,8 ms / 407,8 ms | **269,2 ms** (`OFF`) / 298,8 ms (`ON`) | **304,5 ms (-25% a -36%)** |
| **Remapping nos longos (média)** | 232,8 ms / 194,3 ms | **129,6 ms** (`OFF`) / 134,8 ms (`ON`) | **162,9 ms (-16% a -30%)** |
| **Chamadas de lock `remapping`/frame** | 662,1 / 773,0 | **137,3** (`OFF`) / 145,2 (`ON`) | **133,4 (-80% a -83%)** |
| **Frames usuais (média / submit)** | 117,8–125,2 ms (94,6–101,7 ms) | **102,6 ms (81,4 ms)** (`OFF`) | **103,1 ms (82,6 ms)** |
| **Texturas enviadas / `passed unmapped`** | 86.132 / 19.517 (`pages4`) | 84.230 / 31.651 *(estrangulado + corrida)* | **92.750 / 14.847** *(restaurado)* |
| **Avisos `os error 487` / fallbacks** | 0 | 0 (`OFF`) / **63 (`ON`)** | **0** |

### Descobertas Empíricas Principais
1. **Batching + `HashSet` $O(1)$ + Views Persistentes + `exact_single` (1 pág/view)** entregou queda consistente de **-25% a -43%** nos frames longos de streaming, **-80%** nas aquisições de lock `remapping`, **-15 ms** nos frames usuais (`118–125 ms -> 103 ms`, submit `95–102 ms -> 82 ms`) e **0 avisos `os error 487`**.
2. **`VICTORY_REMAP_COALESCE=ON` (multi-página) foi descartado como padrão:** no mesmo teste A/B de 20 s, foi mais lento (`298,8` vs `269,2 ms`; `Remap` `134,8` vs `129,6 ms`), gerou **63** fallbacks `os error 487` em fronteiras de reservas distintas e elevou em **+22%** os faults de página ausente em `plaincopy` (`12,09 -> 14,74`/frame) porque `UnmapViewOfFile2` desmapeia temporariamente texturas vizinhas da mesma view.
3. **Correção da notificação pós-`MapViewOfFile3` e do backlog `texture_stage_budget`:** reduziu `passed over unmapped` pela metade (`31.651 -> 14.847`) e restaurou o carregamento rápido de paredes e roupas (`92.750` texturas enviadas, `6.700–7.888` na fila).
4. **Endurecimento pós-Rodada 2:** `BATCH_CHUNK_PAGES` reduzido de `512` para `64` (limitando o lock `MAPPING.write()` contra picos de 49–84 ms/chamada), unmap→map imediato por página no modo padrão (janela de ~20 µs em vez de dezenas de ms) e remoção do skip de *no-op* `Some -> Some`.

---

## 5. Testes Adicionados e Verificação

- **Testes unitários adicionados (4):**
  - `victory_hle::modules::xmem::tests::sec_reserve_cross_view_commit_and_persistent_view_are_coherent`
  - `victory_hle::modules::xmem::tests::map_alias_batch_coalesces_splits_and_handles_placeholders`
  - `victory_gpu::inplace::tests::pages_of_bounded_respects_limit_and_removes_shared_views_in_o1`
  - `victory_gpu::draw::tests::texture_stage_budget_smooths_gameplay_without_slowing_loading_screens`
- **Testes de integração em `/tests` (2):**
  - `tests/phase3_streaming_and_xmem.rs`:
    - `batched_page_mapping_coalesces_safely_without_cross_page_corruption`
    - `texture_budget_smoothing_separates_loading_screens_from_3d_gameplay`
- **Bateria completa executada no workspace:**
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`: limpo (0 avisos)
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: limpo (0 avisos)
  - `cargo test --workspace --locked`: **624 passed, 0 failed, 12 ignored**
  - `cargo xtask policy`: aprovado (sem violações de política de assets)

---

## 6. Pontos Abertos (`[INCERTEZA]`)

- `[INCERTEZA]` Na Rodada 2 ainda foram observados rostos intermitentemente pretos ou com pontos coloridos em alguns NPCs — fenômeno já documentado no fork upstream (*"face faults come and go between launches"* em `README.md`, combinado com pressão de VRAM de `5.865` passes sem espaço em `9,83 / 10,88 GB`, `11.620` slots de texturas colocadas escritos pelo DirectStorage após o primeiro upload sob `VICTORY_PAGE_WRITES=guards`, e ausência da iluminação indireta/RT da Fase 5). O endurecimento pós-Rodada 2 (`BATCH_CHUNK_PAGES = 64` + unmap→map imediato por página + não pular `Some -> Some`) reduz em ~4.000× a janela de corrida no `xmem`, ficando a validação visual isolada (incluindo teste opcional com `VICTORY_XMEM_PERSISTENT_VIEW=0` ou `VICTORY_PAGE_WRITES=1`) registrada para verificação.
