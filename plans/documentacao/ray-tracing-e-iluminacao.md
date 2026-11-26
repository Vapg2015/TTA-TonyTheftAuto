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

### 2.3. Pré-Mapeamento Limitado de Extensões de Alocação Raw (`crates/victory-gpu/src/{memory.rs, shadow.rs, draw.rs, lib.rs}` e `crates/victory-hle/src/modules/xmem.rs`)

- Removido `#[cfg(feature = "diagnostics")]` de `shadow::extent(address)` para consulta direta de buffers D3D12 registrados.
- Adicionado registro leve de intervalos mesclados `ALLOCATIONS` (`BTreeMap<u64, u64>`) em `memory.rs` — alimentado diretamente por `xmem.rs` em `XMemVirtualAlloc(..., MEM_COMMIT)`, `map_inner` e limpo/dividido em `unmap_span` via `title_memory_alloc` / `title_memory_free` (**zero chamadas `VirtualQuery` no caminho quente**, evitando o stall de 8,8 ms em blocos de 1,1 GB documentado em `texture.rs`).
- Implementado `plan_premap_cells(address, alloc_span, max_bytes)` com teto configurável por `VICTORY_MEMORY_PREMAP_MB` (padrão **`16` MiB** = 4 células de 4 MiB; `0` restaura o modo legado de 2 células):
  - Quando a alocação inteira cabe no limite (ex.: estrutura BVH de 8–16 MiB), pré-mapeia **todas as células** (incluindo cabeçalhos antes de `address` e nós posteriores).
  - Quando `address` cai dentro de um pool grande (ex.: heap sub-alocado de 512 MiB–1,1 GiB), centraliza uma janela limitada de `max_bytes` ao redor da célula de `address` (1 célula atrás + células à frente) sem esgotar o limite de `COPIES = 1023` nem inflar o copy-back.
- Atualizado `Memory::take_faults()` para pré-mapear via `self.name(...)` em torno de páginas com fault (e registrar `copies` no log de aviso), e atualizado `draw.rs::memory_ready()` para também pré-mapear endereços resolvidos de `USER_VIEW_ADDRESS` em `Root::Table`.

---

## 3. Switches de Ambiente da Fase 5

| Variável | Padrão | Efeito |
| :--- | :--- | :--- |
| `VICTORY_BVH_BUILDER` | `0` (opt-in) | `1` habilita os 52 pipelines do construtor de BVH (regra *all-or-none*, agora 52/52 criados em `wave32`). |
| `VICTORY_BVH_QUARANTINE` | `0` (opt-in) | `1` executa todos os 52 estágios do builder na GPU sem copiar escritas de volta para a memória CPU do título (modo seguro para primeira validação). |
| `VICTORY_MEMORY_PREMAP_MB` | `16` | Limite máximo (em MiB) pré-mapeado por endereço raw nomeado em `memory.rs` (`0` = comportamento legado de 2 células de 4 MiB). |

---

## 4. Verificação Automatizada e Lacunas Empíricas

### Validado em Testes Automatizados e Offline na RTX 4070 (`wave32` + `dxil.dll`):
- `victory-shader` (`wave64_tests`):
  - `wave_uniform_prefix_scan_loop_lowers_on_wave32_without_barriers` — compilado para `wave32`, validado em `dxil.dll` e executado no hardware RTX 4070 (soma exclusiva `11 + 12 + 13 = 36` exata em 256 threads).
  - `non_uniform_readfirstlane_inside_wave_loop_is_still_refused` — prova negativa de soundness para semente por lane `v0`.
  - `dynamic_resource_heap_descriptor_address_uses_view_address_table` — valida emissão de `SLOT_VIEW_ADDRESSES` em `root_srvs` + `dxil.dll`.
  - `native_wave32_mask_elsewhere_widens_without_barriers` — valida `MASK_ELSEWHERE` com widening sem barreiras e execução no hardware RTX 4070 (`popcount(~exec_lo) == 22`).
- `victory-gpu` (`memory::tests`): 4 testes unitários cobrindo `plan_premap_cells` (alocação completa, janela centralizada em pool de 1 GiB, fallback legado `max_bytes = 0` e endereço desconhecido) e merge/split de `ALLOCATIONS`.
- `tests/phase5_ray_tracing.rs`: 3 testes de integração de regressão na suíte raiz `/tests`.
- Validação offline `victory translate --validate --pipelines` (`VICTORY_HOST_MAX_WAVE=32`): **52/52** programas compute do builder + **5/5** programas de shadow-mask ray traversal validados no `dxil.dll` e com pipelines D3D12 criados na RTX 4070.

### `[INCERTEZA]` Pendente de Execução ao Vivo pelo Usuário:
- `[INCERTEZA]` Estabilidade ao vivo e contagem real de `title memory by address` faults em modo quarentena (`VICTORY_BVH_BUILDER=1` + `VICTORY_BVH_QUARANTINE=1`).
- `[INCERTEZA]` Qualidade visual da iluminação indireta/sombras em interiores e personagens sombreados, bem como impacto de frame-time/VRAM no modo completo (`VICTORY_BVH_BUILDER=1` sem quarentena).
