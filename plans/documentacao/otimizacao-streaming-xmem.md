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
  - Processa em blocos de até `BATCH_CHUNK_PAGES = 512` páginas sob um único par de locks `PHYSICAL.lock()` + `title_memory_remapping()` (evitando inanição de leitores em limpezas massivas de inicialização e reduzindo centenas de aquisições de lock para 1–2 por frame de streaming).
  - Resolve dependências encadeadas dentro do bloco (`overlay`), deduplica múltiplas escritas ao mesmo destino (*last writer wins*) e ignora *no-ops* (`dest_already_matches`).
  - Agrupa destinos contíguos em spans antes de chamar `unmap_span`, desmontando views multi-página uma única vez (eliminando o custo $O(K^2)$) e emitindo uma única notificação `title_memory_remapped` por span contínuo.
  - Em remapeamentos 1:1 onde `unmap_span` acabou de produzir um placeholder exato de 64 KiB (`exact_single`), `map_inner` vai direto para `MapViewOfFile3` sem `VirtualQuery` nem `VirtualFree`.
  - Implementado `prepare_placeholder(base, len)` usando `VirtualQuery` + `MEM_PRESERVE_PLACEHOLDER` (corte de bordas externas desalinhadas) + **`MEM_COALESCE_PLACEHOLDERS` (`0x0000_0001`)** para fundir placeholders fragmentados em um placeholder exato.
  - Adicionado switch **`VICTORY_REMAP_COALESCE=1|alt`** (desligado por padrão para validação A/B segura): coalesce páginas de destino contíguas **somente** quando pertencem à mesma seção com índices físicos estritamente consecutivos (`Arc::ptr_eq(&first.section, &next.section) && next.index == first.index + run`), com fallback automático página a página caso `MapViewOfFile3` falhe (garantindo zero páginas descartadas) e telemetria a cada fase de 20 s no modo `alt`.

### 2.4. Orçamento Cumulativo e Suavização de Upload de Texturas (`draw.rs`, `lib.rs`)
- Adicionado acumulador por frame `SPENT_US: AtomicU64` em `heap_textures` para que múltiplos passes não-early/não-bake compartilhem um único orçamento de tempo por frame (preservando os orçamentos dedicados de `early_textures` e passes de bake).
- Adicionado switch opt-in **`VICTORY_TEXTURE_SMOOTH_MS=<ms>`** (ex.: `24`) e função pura `victory_gpu::texture_stage_budget`:
  - Em telas de carregamento (`recent_draws < 256`), mantém o orçamento completo (`250 ms`, até `3×` catchup = `750 ms` quando `due_len >= 1024`) para não desacelerar loads.
  - Em gameplay 3D ativo (`recent_draws >= 256`), limita o tempo acumulado de upload por frame a `smooth_ms` (e desativa o burst `3×`), drenando texturas de streaming suavemente entre frames sem picos de 185–250 ms.

---

## 3. Variáveis de Ambiente da Fase 3

| Variável | Valores | Padrão | Comportamento |
|----------|---------|--------|---------------|
| `VICTORY_XMEM_PERSISTENT_VIEW` | `1` / `0` | `1` (ativo) | Reutiliza uma view persistente por seção `SEC_RESERVE` em `write_physical`/`page_window` (DirectStorage). `0` volta para views temporárias por leitura. |
| `VICTORY_REMAP_COALESCE` | `0` / `1` / `alt` | `0` (desligado) | Coalesce runs fisicamente contínuos em `map_alias_batch` usando `MEM_COALESCE_PLACEHOLDERS`. `alt` alterna 20 s ligado / 20 s desligado registrando telemetria completa no log. |
| `VICTORY_TEXTURE_SMOOTH_MS` | `<ms>` (ex.: `24`) | unset (desligado) | Limita o orçamento cumulativo de tempo por frame de `heap_textures` durante gameplay 3D (`>= 256` draws), mantendo velocidade máxima em telas de loading (`< 256` draws). |

---

## 4. Testes Adicionados e Verificação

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

## 5. Pontos Pendentes de Confirmação ao Vivo (`[INCERTEZA]`)

- `[INCERTEZA]` A confirmação visual em gameplay real de ausência total de corrupção em rostos (pretos/vermelhos) durante ciclos `ON` de `VICTORY_REMAP_COALESCE=alt` e a medição empírica da redução de `RemapMs`, `DiskMs` e `TexMs` no PC alvo (i7-12700KF + RTX 4070 12 GB) dependem da sessão de teste ao vivo com o perfil `diag`.
- `[INCERTEZA]` O valor ótimo de `VICTORY_TEXTURE_SMOOTH_MS` (ponto inicial sugerido: `24 ms`) entre fluidez de frame e velocidade de carregamento de mips de alta resolução em movimento rápido será calibrado com os dados da sessão ao vivo.
