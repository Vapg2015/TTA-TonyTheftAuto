# Fase 5 — Iluminação Completa em Áreas Sombreadas (Ray Tracing End-to-End em GPU Wave32)

> **Data:** 2026-11-26  
> **Hardware Alvo:** Intel Core i7-12700KF (8P/16T + 4E/4T) + NVIDIA GeForce RTX 4070 12 GB (`wave32`, `min=32 max=32`, SM 6.6) + 32 GB RAM  
> **Escopo:** Habilitar os 52/52 shaders do construtor de BVH (`XboxBvhBuilder.dll`) e os 64/64 shaders de traversal `image_bvh*` em GPUs `wave32`, e pré-mapear a extensão de alocações raw de 40 bits em `crates/victory-gpu/src/memory.rs`.

---

## 1. Diagnóstico das Causas-Raiz (Estado Anterior à Fase 5)

Na arquitetura de ray tracing descrita em [`docs/fork-ray-tracing.md`](../../docs/fork-ray-tracing.md), a iluminação indireta (probes/bounce light) e as sombras ray-traced de sol e lâmpadas executam em compute shaders sobre duas camadas:

1. **Construtor de BVH (`XboxBvhBuilder.dll`, 52 programas compute):**
   - Anteriormente, 49 de 52 programas traduziam em `wave32` (RTX 4070), enquanto **3 programas de prefix scan em LDS (grupos de 256 e 512 threads)** falhavam com `emit: a first-lane read where not every lane runs`.
   - Por causa da trava de segurança *all-or-none* (`crates/victory-gpu/src/pipeline.rs`), bastava 1 pipeline do builder falhar para o runtime descartar todos os dispatches do construtor, deixando as áreas sombreadas completamente pretas mesmo com `VICTORY_BVH_BUILDER=1`.
   - **Causa exata:** Os 3 shaders calculam o índice da wave do console (`v_lshrrev_b32 wave_idx, 6, tid_x` em grupos cuja dimensão X é múltipla de 64) e executam um loop por wave (`v_cmpx_ne_u32 exec, 0, wave_idx` / `v_cmpx_eq_u32 exec, s_iter, wave_idx`) somando parciais lidas via `ds_read_b32` em endereço uniforme e passando a soma para um escalar via `v_readfirstlane_b32`. Embora diferentes waves do mesmo thread group tomem caminhos diferentes (impedindo barreiras de grupo no loop), **todas as 64 lanes de cada wave do console (ambas as metades `wave32`) percorrem o mesmo caminho e mantêm o mesmo valor**. A análise `lane_uniform()` anterior não reconhecia `ThreadIdInGroup(0) >> 6`, leituras `ds_read*` em endereço uniforme, predicados `v_cmp*`/`v_cmpx*` sobre operandos uniformes, nem phis carregados em loops wave-uniformes.

2. **Shaders de Traversal de Shadow-Mask (5 programas faltantes de 64 `image_bvh*`):**
   - Dos 64 programas de traversal com `image_bvh*`, 59 traduziam; os **5 programas de shadow-mask** falhavam em dois pontos distintos:
     - **Descritor dinâmico no `ResourceHeap` lido apenas como endereço (`emit: a descriptor read only as data`):** Enquanto os 59 programas anteriores liam o descritor da BVH a partir de uma entrada estática de `RootType::Table` (resolvida por `USER_VIEW_ADDRESS`), os 5 programas de shadow-mask carregam um descritor de 4 dwords dinamicamente via `s_load_dwordx4` a partir de `RootType::ResourceHeap` usando índice computado, extraindo os 40–48 bits do endereço virtual do título para percorrer a BVH em memória raw.
     - **Máscara de complemento lida como dado em compute nativo `wave32` (`emit: a lane mask holding lanes elsewhere read as data`):** O 5º programa (variante adaptativa, nativo `wave32` do console) lê uma máscara fora de `st.active` dentro de um skip por lane. Como `lower::mask_dword()` só marcava `whole` / `need(made)` quando `self.exchange.is_some()` (programas `wave64` divididos em metades) e `emit/mod.rs` só acionava `widen()` para `LANE_MASK` (omitindo `MASK_ELSEWHERE`), a variante adaptativa não tinha seus 3 skips por lane promovidos para wave-wide (`waveAnyTrue`/`waveAllTrue`, com **zero barreiras** em `wave32` nativo).

3. **Diretório de Memória por Endereço Raw de 40 bits (`crates/victory-gpu/src/memory.rs`):**
   - `Memory::name(address)` mapeava apenas a célula de 4 MiB de `address` e a célula seguinte (`address + 4 MiB`), sem consultar a extensão da alocação do título. Ponteiros indiretos em estágios como `InitHeaders` ou `LoadInstances` (ou endereços antes de `address` na mesma alocação de BVH) encontravam páginas vazias no 1º frame (retornando `0` em leituras e descartando escritas), só sendo mapeados um por um via buffer de `faults` nos frames seguintes.
   - Além disso, `draw.rs::memory_ready()` pré-mapeava `Root::View` e `Root::Constants`, mas não incluía endereços de buffers/estruturas de aceleração expostos via `USER_VIEW_ADDRESS` em `Root::Table`.

---

## 2. Soluções Implementadas

### 2.1. Análise de Uniformidade por Console-Wave em Ponto Fixo (`crates/victory-shader/src/emit/uniform.rs`)

- Extraído `branch_regions(st, uniform_branch)` compartilhado por `lane_regions` (blocos uniformes no **thread group**, usados para barreiras de grupo) e `lane_uniform` (blocos uniformes na **console wave**, sem jamais inserir barreiras de grupo em loops onde waves distintas divergem).
- Atualizado `lane_uniform(p, st, io, native, all)` para ponto fixo decrescente (*greatest fixed point*, idêntico à `UniformityAnalysis` padrão de compiladores):
  - **Sementes wave-uniformes:** `GroupId`, `GroupInfo`, `MeshGroup`; em `StageIo::Cs(cs)` quando `threads[0] % wave == 0` (ou `total <= wave`), marca `ThreadIdInGroup(1)`, `ThreadIdInGroup(2)` e shifts `v_lshrrev_b32(k, tid_x)` / `v_lshr_b32(tid_x, k)` com `k >= log2(wave)` como wave-uniformes.
  - **Propagação:** `Fields::Valu` (incluindo `v_cmp_*` / `v_cmpx_*` produzindo `Atom::Lane` uniformes), `Fields::Ds` para `ds_read*` (`!gds`) em endereço wave-uniforme, máscaras `Atom::Phi` em blocos onde todas as lanes da wave chegam juntas (`wave_all`), guardas wave-uniformes preservando `old` uniforme, e phis `Reg::V` carregados em loops wave-uniformes.
  - **Proteção contra circularidade (soundness):** escalares escritos por `v_readfirstlane_b32` / `v_readlane_b32` em blocos `!all[b]` (e seus dependentes SALU/SCC) participam do mesmo ponto fixo (`suspect_s`), garantindo que um VGPR não uniforme (ex.: semente `v0`) **jamais** se auto-justifique através de `v_readfirstlane_b32`.
- **Resultado verificado offline na RTX 4070 (`wave32` + `dxil.dll`):** **52 de 52** programas compute do construtor de BVH emitidos, **52 validados** pelo `dxil.dll` do Windows SDK e **52 pipelines D3D12 criados** na RTX 4070 sem nenhum shortcut inseguro.

### 2.2. Tabela de Endereços por Slot do Heap (`SLOT_VIEW_ADDRESSES`) e `MASK_ELSEWHERE` Nativo `wave32`

- **`crates/victory-shader/src/emit/{shader.rs, mod.rs, lower.rs}`:**
  - Adicionado o root SRV interno `SLOT_VIEW_ADDRESSES = 252` (`t252` em `ROOT_CBV_SPACE`): buffer raw de `SLOT_STRIDES_COUNT` pares `(lo, hi)` (8 bytes/slot) contendo o endereço virtual de 64 bits do título para cada slot do view heap.
  - Estendido `Lower::view_address(site)` para suportar `RootType::ResourceHeap` (além de `RootType::Table` estático), calculando o índice do slot via `heap_index(site, 0, false)`, aplicando clamp em `SLOT_STRIDES_COUNT - 1` e carregando `(lo, hi)` em uma única `rawBufferLoad.f32` de 2 dwords (`mask = 3`).
  - Estendido `Lower::mask_dword()` e `emit/mod.rs` para suportar `MASK_ELSEWHERE` em compute nativo `wave32` (`native_console`), permitindo que `widen()` promova skips por lane ao redor da escrita da máscara com **zero barreiras**.
- **`crates/victory-gpu/src/{descriptor/host.rs, pipeline/host.rs, draw.rs}`:**
  - Adicionado `view_title_address(view: &View) -> Option<u64>` cobrindo buffer SRVs/UAVs (incluindo `View::Placed`), SRVs sem descritor, CBVs e `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE` (`Location`).
  - Adicionado buffer upload `HostHeap::view_addresses` (`SLOT_STRIDES_COUNT * 8` bytes, atualizado em tempo real dentro de `HostHeap::note_buffer` a cada criação/cópia de descritor), mantido como root SRV em `pipeline/host.rs` e vinculado via `draw.rs::heap_view_addresses()`.
- **Resultado verificado offline na RTX 4070 (`wave32` + `dxil.dll`):** **5 de 5** programas de shadow-mask ray traversal emitidos, **5 validados** pelo `dxil.dll` e **5 pipelines D3D12 criados** na RTX 4070 (elevando traversal `image_bvh*` de 59/64 para **64/64 = 100%**).

### 2.3. Pré-Mapeamento Limitado de Extensões Raw e Proteção de Commit Windows (`crates/victory-gpu/src/{memory.rs, shadow.rs, draw.rs, lib.rs}` e `crates/victory-hle/src/modules/xmem.rs`)

- Removido `#[cfg(feature = "diagnostics")]` de `shadow::extent(address)` para consulta direta de buffers D3D12 registrados.
- Adicionado registro leve de intervalos mesclados `ALLOCATIONS` (`BTreeMap<u64, u64>`) em `memory.rs` — alimentado diretamente por `xmem.rs` em `XMemVirtualAlloc(..., MEM_COMMIT)`, `map_inner` e limpo/dividido em `unmap_span` via `title_memory_alloc` / `title_memory_free` (**zero chamadas `VirtualQuery` no caminho quente**, evitando o stall de 8,8 ms em blocos de 1,1 GB documentado em `texture.rs`).
- **Endurecimento de commit e correção do vazamento de copy-back em quarentena/traversal (Rodadas 2 e 3):**
  - Na Rodada 1 ao vivo em 32 GB RAM (~37,7 GB de commit total no SO), todos os **53 pipelines** do construtor de BVH ativaram na RTX 4070 sem travamento de GPU nem falha de shader (`the ray-tracing structure builder runs: all of its programs have host pipelines pipelines=53`), porém `memory.rs` expandiu constantes especulativas e 819 faults de quarentena (`first=0x10000`) por 16 MiB cada (`copies=402 -> 645`, `loose windows 750 -> 942` = `3.768 MB`), levando o Windows a `0 MB left to commit` e causando `0xc0000005`.
  - Na Rodada 2 ao vivo (com os limites de commit), o OOM desapareceu (o pagefile dinâmico do Windows expandiu para ~50 GB com `1,85 GB` livre e `copies` estabilizou em `185`, rejeitando `1.616` endereços não-título), porém foram diagnosticadas **duas causas-raiz distintas**:
    1. **Vazamento de `VICTORY_BVH_QUARANTINE=1` e copy-back espúrio de +329–418 ms/frame em shaders de traversal (`draw.rs`, `pipeline.rs`):** `draw.rs::bind()` passava `writes = t.stores && !builder_quarantined` para `memory::ready()`. Como os shaders de traversal `image_bvh*` têm `t.stores = true` (por gravarem sua saída em UAVs `Mubuf`/imagem normais, nunca em `SLOT_MEMORY`) e não são do builder, **todo dispatch de traversal marcava todas as 136–185 janelas de 4 MiB de `memory.rs` (`544–740 MB`) como `gpu_writes`** — elevando `compared after submissions` de `0` para `136 ranges`, `copy-back` para `329–418 ms/frame`, e copiando as escritas em quarentena do builder de volta para a RAM CPU do título (além de `STORES.set(t.stores)` ignorar `builder_quarantined`).
    2. **Inanição de `memory.rs` por piso de commit acima da folga ociosa do pagefile dinâmico do Windows (`memory.rs`):** o Windows mantém `CommitLimit - CommitTotal` em torno de `550–1.000 MB` antes de expandir o pagefile sob demanda; o piso de `1024 MiB` travou `memory.rs` em `copies = 0` por 15 segundos (`116.200` rejeições `rejected_commit`) e depois gotejou `16` páginas/frame por mais 10 s, forçando os 53 estágios do builder a rodar sobre memória raw incompleta (gerando offsets corrompidos com padrões de AABB que o vazamento acima gravou sobre ponteiros do título).
  - **Correções cirúrgicas aplicadas em `crates/victory-gpu/src/{pipeline.rs, draw.rs, memory.rs}`:**
    1. **Classificação dedicada `code_stores_raw_memory` (`Translated::memory_stores` em `pipeline.rs` + `draw.rs`):** apenas shaders cujo bytecode GFX10 executa `store`/`atomic` em `Encoding::Global | Flat | Smem` (excluindo `scratch`) marcam `memory.rs` como `gpu_writes`; shaders `image_bvh*` read-only em `SLOT_MEMORY` deixam de disparar copy-back sobre as janelas de 4 MiB (eliminando o overhead de 329–418 ms/frame), `STORES.set(t.stores && !quarantined)` protege table UAVs, e `quarantine_active()` bloqueia 100% do copy-back em `memory::ready()` quando `VICTORY_BVH_QUARANTINE=1`.
    2. **Separação estrita entre endereços autoritativos e especulativos (`name` vs `name_speculative` vs `take_faults`):** `Root::View` e `USER_VIEW_ADDRESS` em buffers D3D12 já registrados (`shadow::extent`) mapeiam apenas aquele buffer em 1 cópia; endereços autoritativos em memória solta usam `plan_premap_cells()` com teto padrão **`DEFAULT_PREMAP_MIB = 8` MiB**; constantes especulativas e `take_faults()` exigem `allocation_extent(start).is_some()` (`require_tracked = true`) e mapeiam 1 célula/buffer com teto de **`MAX_FAULT_COPIES_PER_FRAME = 64`** (convergindo ~89 páginas indiretas em 2 frames).
    3. **Limites calibrados e otimização da thread de submissão + auto-quarentena por fault (Rodada 4):**
       - Na Rodada 3 ao vivo (8 minutos completos de mundo 3D com **0 crashes, 0 erros, 0 GPU hangs, `compared after submissions: 0 ranges`**, grande melhora na iluminação interna dos ambientes e 0 pontos coloridos nos rostos), foram observados dois gargalos residuais:
         1. `memory.rs` atingiu o limite `384` em apenas 7 segundos (`from_root=168`, `from_const=26`, `from_fault=190`), deixando `100–257` páginas de BVH por frame retornando zeros (explicando NPCs ainda sem iluminação interna), embora o PC ainda mantivesse `1,9–2,4 GB` de commit livre.
         2. Listas de traversal somente-leitura (~8–10 submissões/frame) chamavam `shadow.refresh()` sobre todas as `384` cópias (`1,54 GiB`), elevando `refreshes` de `17,2 -> 39,3 GB/frame` e `watches` de `20,2 -> 46,7 ms` (**98,8% inalterados!**), somando `+60–80 ms/frame` na thread de submissão (`copies: 33,7 -> 90,6–125,5 ms`) e atrasando o streaming de texturas (`7.663–8.756 waiting`, `11.581 passed over unmapped`).
       - **Correções das Rodadas 4 e 5:**
         - **`should_bulk_refresh()` (`VICTORY_MEMORY_REFRESH_ALL=1` para reverter):** quando o BVH builder está ativo (`pipeline::builder_active()`), apenas listas do builder ou escritoras (`memory_stores`) executam refresh em lote sobre todas as cópias; listas de traversal somente-leitura atualizam apenas cópias recém-adicionadas e cópias nomeadas pelo dispatch. **Confirmado ao vivo na Rodada 4:** mesmo com 67% mais cópias (`384 -> 640`), `copies` na thread de submissão caiu **-44%** (`90,6–125,5 -> 49,7–69,8 ms`), `watches` caiu quase **-50%** (`13,2–14,1 -> 7,1–7,9 GB`) e `usual frame` melhorou de `140–283 ms` para **`110–139 ms`**.
         - **Auto-quarentena sensível a faults para o Modo Completo (`allow_raw_memory_writeback()`, `VICTORY_BVH_AUTO_QUARANTINE=1` padrão, `0` desativa):** na Rodada 4, o teto `640` parou a apenas **`10–11` páginas faltantes** (`unmapped_title=10..11`), e a auto-quarentena evitou um crash mantendo `compared after submissions: 0 ranges` durante 9 minutos de gameplay sem nenhum crash.
         - **Convergência para `0` páginas faltantes e +1 GB de VRAM para texturas (Rodada 5):**
           1. **`DEFAULT_MAX_COPIES` elevado de `640` → `960`** (de `1023`) e **`MAX_FAULT_COPIES_PER_FRAME` de `64` → `128`**: a Rodada 4 comprovou que subir `384 -> 640` acrescentou apenas **`+88 MB`** de RAM privada (`26.401 -> 26.489 MB`) e **0 janelas soltas extras** (`1.170 -> 1.160`), porque a grande maioria das cópias reutiliza `Shadow`s já residentes; `960` permite eliminar as últimas `10–11` páginas faltantes que causavam gravações corrompidas do builder em VRAM compartilhada (artefatos esticados saindo de personagens/NPCs) e liberar a transição da auto-quarentena para writeback completo.
           2. **Reuso zero-commit de `Shadow`s residentes (`shadow::existing` em `crates/victory-gpu/src/shadow.rs`):** `memory.rs::map()` agora consulta `shadow::existing` **antes** do freio `VICTORY_MEMORY_COMMIT_FLOOR_MB` (só exigindo margem de commit quando precisaria alocar uma janela nova), eliminando o gargalo do Frame 1 (`copies=34`, `rejected_commit=21.345`, `unmapped_title=764`).
           3. **+1,0 GB de VRAM dedicado liberado para texturas nos launchers locais:** redução de `VICTORY_CARD_WINDOWS_MB=1024 -> 512` e `VICTORY_CARD_BUFFERS_MB=1280 -> 768` (`2,3 GB -> 1,28 GB`), ampliando o espaço de texturas na RTX 4070 para combater as `67.239` evictions / `3.528` passes sem espaço e as falhas de paredes/corpos em cutscenes in-game.

---

## 3. Switches de Ambiente da Fase 5

| Variável | Padrão | Efeito |
| :--- | :--- | :--- |
| `VICTORY_BVH_BUILDER` | `0` (opt-in) | `1` habilita os 52 pipelines do construtor de BVH (regra *all-or-none*, agora 52/52 criados em `wave32`). |
| `VICTORY_BVH_QUARANTINE` | `0` (opt-in) | `1` executa todos os 52 estágios do builder na GPU isolando 100% das escritas (table UAV, root UAV e `SLOT_MEMORY`) nas cópias host sem copiar de volta para a RAM CPU do título. |
| `VICTORY_BVH_AUTO_QUARANTINE` | `1` (on) | No Modo Completo (`VICTORY_BVH_BUILDER=1`), retém automaticamente o copy-back do builder até 2 frames consecutivos sem páginas committed do título faltando em `memory.rs` (`0` desativa). |
| `VICTORY_MEMORY_PREMAP_MB` | `8` | Limite máximo (em MiB) pré-mapeado por endereço raw autoritativo em memória solta (`0` = modo legado de 2 células de 4 MiB). |
| `VICTORY_MEMORY_MAX_COPIES` | `960` | Teto de cópias permanentes numeradas em `memory.rs` (`1..=1023`), dando folga acima do teto de `640` que parou a 10–11 páginas de convergir na Rodada 4. |
| `VICTORY_MEMORY_COMMIT_FLOOR_MB` | `256` | Margem mínima (em MiB) de commit livre do Windows preservada antes de `memory.rs` alocar uma nova cópia (não bloqueia `shadow::existing`, custo 0 bytes; `0` desativa). |
| `VICTORY_MEMORY_REFRESH_ALL` | `0` (off) | `1` restaura o refresh em lote de todas as cópias de `memory.rs` também nas listas de traversal somente-leitura. |

---

## 4. Verificação Automatizada, Resultados ao Vivo e Lacunas Empíricas

### Validado em Testes Automatizados e Offline na RTX 4070 (`wave32` + `dxil.dll`):
- `victory-shader` (`wave64_tests`):
  - `wave_uniform_prefix_scan_loop_lowers_on_wave32_without_barriers` — compilado para `wave32`, validado em `dxil.dll` e executado no hardware RTX 4070 (soma exclusiva `11 + 12 + 13 = 36` exata em 256 threads).
  - `non_uniform_readfirstlane_inside_wave_loop_is_still_refused` — prova negativa de soundness para semente por lane `v0`.
  - `dynamic_resource_heap_descriptor_address_uses_view_address_table` — valida emissão de `SLOT_VIEW_ADDRESSES` em `root_srvs` + `dxil.dll`.
  - `native_wave32_mask_elsewhere_widens_without_barriers` — valida `MASK_ELSEWHERE` com widening sem barreiras e execução no hardware RTX 4070 (`popcount(~exec_lo) == 22`).
- `victory-gpu`:
  - `memory::tests` (6 testes unitários): `plan_premap_cells`, merge/split de `ALLOCATIONS`, `has_commit_headroom`, `shadow::existing` em endereço não mapeado, constantes padrão (`8 / 960 / 256`), `should_bulk_refresh` e `allow_raw_memory_writeback`.
  - `pipeline::raw_memory_store_tests` (1 teste unitário): valida `code_stores_raw_memory` distinguindo traversal read-only e `scratch` de `global_store`/`global_atomic`.
- `tests/phase5_ray_tracing.rs`: 5 testes de integração de regressão na suíte raiz `/tests`.
- Validação offline `victory translate --validate --pipelines` (`VICTORY_HOST_MAX_WAVE=32`): **52/52** programas compute do builder + **5/5** programas de shadow-mask ray traversal validados no `dxil.dll` e com pipelines D3D12 criados na RTX 4070.

### Validado ao Vivo na RTX 4070 (Rodadas 3 e 4 — Quarentena & Modo Completo):
- **Rodada 3 (Quarentena — 8 min em mundo 3D, `live-run-phase5-quarantine.log`):** **0 crashes/erros/hangs**, `pipelines=53`, `dropped: 350 -> 4–5/frame`, `compared after submissions: 0 ranges`, grande melhora na iluminação interna dos ambientes e 0 pontos coloridos nos rostos.
- **Rodada 4 (Modo Completo c/ auto-quarentena — 9 min no prólogo, `live-run-phase5-full.log`):**
  - **0 crashes, 0 erros, 0 GPU hangs, 0 `device removed`**; grande melhora na iluminação durante a gameplay, braços dos personagens voltaram a aparecer, 0 pontos coloridos nos rostos.
  - **`should_bulk_refresh` validado ao vivo:** `copies` caiu **-44%** (`90,6–125,5 -> 49,7–69,8 ms`), `watches` quase **-50%** (`13,2–14,1 -> 7,1–7,9 GB`) e `usual frame` caiu para **`110–139 ms`** (com GPU `all other lists` em `62,7–98,0 ms` executando o ray tracing completo).
  - **Causas dos artefatos diagnosticadas para a Rodada 5:** (a) `limit=640` parou a apenas **`10–11` páginas faltantes** (`maxPriv = 26.489 MB`, só `+88 MB` vs `384`) e `floor=256` pausou em `copies=34` (`unmapped_title=764`) no Frame 1 — mantendo a auto-quarentena ativa e gerando artefatos esticados em personagens/NPCs por gravações parciais do builder em buffers VRAM compartilhados; (b) `2,3 GB` de buffers em VRAM espremeram as texturas (`67.239` evictions, `3.528` passes sem espaço, `14.555` puladas não-mapeadas), causando paredes/partes de corpo invisíveis em cutscenes in-game.

### `[INCERTEZA]` Pendente de Reexecução ao Vivo pelo Usuário (Rodada 5 — Modo Completo):
- `[INCERTEZA]` Convergência completa de `memory.rs` para `unmapped_title = 0` (`<= 960` cópias) com transição `auto-quarantine released for full writeback`, eliminação dos artefatos esticados em personagens/NPCs e melhora no carregamento de paredes/corpos em cutscenes com o +1,0 GB extra de VRAM para texturas.
