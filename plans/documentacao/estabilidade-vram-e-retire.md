# Fase 1: Estabilidade da GPU (Prevenção de `DXGI_ERROR_DEVICE_REMOVED`) e Gestão Segura de VRAM (12 GB)

> **Data:** 2026-11-25  
> **Escopo:** Auditoria completa de tempo de vida de recursos D3D12, sincronização de aposentadoria (`retire`/`bury`) entre direct queue e copy queues (`queue2`), retenção em command lists/descriptor heaps, hardening do read-back de texturas (`texback`), gestão de VRAM sob o orçamento de ~10,2 GiB da RTX 4070 12 GB e eliminação do crash de teardown paralelo (`0xc0000005`) na suíte de testes de `victory-gpu`.  
> **Hardware Alvo:** Intel Core i7-12700KF | NVIDIA RTX 4070 12 GB | 32 GB RAM | SSD 1 TB.

---

## 1. Contexto e Motivação

Nos logs de referência mais recentes do fork (`README.md`), ocorreram duas perdas de dispositivo (`DXGI_ERROR_DEVICE_REMOVED`) durante sessões reais de gameplay:
- **Run 276 (após 6 minutos com `VICTORY_TEXTURE_BACK=1`):** dois eventos do driver seguidos de hang / `device removed`.
- **Run 277 (após 49 minutos):** `device removed` 8 ms após um `sweep` liberar 150 cópias de textura enquanto o uso de VRAM estava próximo do limite do orçamento DXGI da RTX 4070 12 GB (~10,2 GiB), momento em que `vram_idle_ms` reduz a janela de ociosidade para 1.000 ms.

Além disso, durante a Fase 0 foi observada uma falha intermitente (`~1 em 5` execuções paralelas) com código `0xc0000005` (`STATUS_ACCESS_VIOLATION`) ao rodar `cargo test -p victory-gpu --lib`.

Uma auditoria completa de `crates/victory-gpu/src/` comprovou **8 causas-raiz concretas de risco de `Use-After-Free` (UAF), corrupção de estado D3D12 ou violação de contrato da API D3D12 no código**, além da causa exata do crash intermitente na suíte paralela.

---

## 2. Causas-Raiz Comprovadas e Correções Cirúrgicas

### 2.1. Destruição prematura de `Tiled` / `ID3D12Heap` enquanto um descriptor slot ainda lia a textura (`descriptor/host.rs`)
- **Causa-raiz:** `HostHeap::kept` armazenava apenas `Option<ID3D12Resource>`, não `Arc<HostTexture>`. Quando o título liberava uma textura *reserved/tiled* (`Resource::drop` -> `retire(host)`), `HostTexture::drop` executava `Tiled::drop`, devolvendo os runs de tiles e podendo destruir o `ID3D12Heap` subjacente enquanto o `ID3D12Resource` permanecia vivo e visível no `HostHeap::kept` para shaders bindless.
- **Correção:** Introduzida a estrutura `KeptResource { resource: ID3D12Resource, _texture: Option<Arc<HostTexture>> }` em `crates/victory-gpu/src/descriptor/host.rs`. A ordem dos campos garante que a referência COM `resource` seja liberada **antes** do `Arc<HostTexture>` (e de eventual `Tiled`). Todos os caminhos de criação de descritor (`make`, `buffer_srv`, `buffer_uav`, `raw_at`, `raw_uav_at`, `shows`, `keep`) passaram a reter `Arc<HostTexture>` via `host_copy()` / `twin()`.

### 2.2. Aposentadoria (`retire`/`bury`) cega às copy queues (`queue2.rs` e `host.rs`) e drops inline de heaps/shadows (`tiles.rs`, `shadow.rs`)
- **Causa-raiz:**
  1. `RETIRED` em `host.rs` acompanhava apenas `STARTED`/`FINISHED` da *direct queue*, ignorando trabalhos ainda em voo nas duas lanes da copy queue (`queue2`: `up` e `down`). Recursos liberados durante um `sweep` ou substituição de textura podiam ser destruídos enquanto uma cópia assíncrona na `queue2` ainda os referenciava.
  2. `tiles::give_back()` descartava `ID3D12Heap` vazio imediatamente dentro do lock de `POOL`.
  3. `shadow::exact()` descartava `Arc<Shadow>` despejados imediatamente em linha, sem aguardar fences.
- **Correção:**
  - `queue2::Lane` passou a manter `sent: AtomicU64` lock-free e o módulo expõe `sent_marks() -> (u64, u64)` e `completed_marks() -> (u64, u64)` (sem inicializar a `OnceLock` de `SECOND` quando inativa).
  - `host::RETIRED` passou a registrar tuplas de watermarks `(direct_started, up_sent, down_sent)` validadas por `pub fn can_bury(mark, done) -> bool` (reexportada em `victory_gpu::can_bury`). Isso protege tanto a direct queue quanto as duas lanes da copy queue **sem causar starvation** sob tráfego contínuo de cópia.
  - `host::sweep()` agora chama `bury(FINISHED.load(Ordering::Acquire))` antes de inspecionar refcounts COM, drenando aposentadorias adiadas pela copy queue.
  - `tiles::give_back()` retira o `ID3D12Heap` de `POOL`, solta o mutex e aposenta o heap via `crate::host::retire(heap)`.
  - `shadow::exact()` coleta `Arc<Shadow>` despejados fora do lock de `EXACT` e os aposenta via `crate::host::retire(shadow)`.

### 2.3. Recursos sem retenção em barreiras UAV/Aliasing (`list.rs`), `OMSetRenderTargets` (`draw.rs`) e `Host::present_now` (`host.rs`) + bug D3D12 em Aliasing Barrier de texturas *committed*
- **Causa-raiz:**
  1. `host_barrier` (`list.rs`) para barreiras `kind == 1` (Aliasing) e `kind == 2` (UAV) e `State::set_targets` (`draw.rs`, `OMSetRenderTargets`) obtinham ponteiros COM brutos sem reter `Arc<HostTexture>` na `HostList`, expondo-os a `let_go_idle()` ou `Resource::drop()` antes do `ExecuteCommandLists` / `Reset`.
  2. `Host::present_now()` sob `late_free_present()` (`execute_own`) não chamava `copy.keep(texture)` / `copy.keep(&back)`.
  3. **Descoberta adicional durante os testes D3D12 da Fase 1:** `host_barrier` repassava texturas *committed* do host (`CreateCommittedResource`) diretamente em `D3D12_RESOURCE_BARRIER_TYPE_ALIASING`. A especificação D3D12 proíbe recursos *committed* em aliasing barriers (que possuem heap implícito dedicado e nunca fazem aliasing no host), fazendo `ID3D12GraphicsCommandList::Close()` falhar com `E_INVALIDARG (0x80070057)`.
- **Correção:**
  - Adicionado `Deferred::kept_textures: Vec<Arc<HostTexture>>` e `HostList::keep_texture(...)` (incluído na checagem de `HostList::untouched()`).
  - `host_barrier` agora retém `Arc<HostTexture>` (ou `twin.colour`) em barreiras UAV (`kind == 2`), e em barreiras Aliasing (`kind == 1`) só emite barreiras para wildcards `NULL` ou recursos *reserved/tiled* (`copy.tiled.is_some()`, retendo o `Arc<HostTexture>`), descartando com segurança aliasing barriers sobre recursos *committed* do host.
  - `State::set_targets` retém cada RTV e DSV via `list.keep_texture(copy)`.
  - `Host::present_now()` retém `texture` e `&back` no command list de apresentação até o `reset()`.

### 2.4. Eliminação de corridas TOCTOU em `&'a ID3D12Resource` sem guarda (`resource.rs`, `host.rs`, `list.rs`, `draw.rs`, `texture.rs`, `queue.rs`)
- **Causa-raiz:** `host_resource()`, `twin_resource()`, `twin_plane_resource()` e `host_made()` retornavam referências `&'a ID3D12Resource` com lifetime fabricado após soltar o `Arc<HostTexture>` retornado por `hosted()`, permitindo corrida TOCTOU com `let_go_idle()` (evicção e recriação de cópia host entre lookups consecutivos como em `HostList::transition()`).
- **Correção:**
  - Todo código de produção em `host.rs`, `list.rs`, `draw.rs`, `texture.rs`, `queue.rs`, `descriptor/host.rs` e `resource.rs` passou a manter `Arc<HostTexture>` (`host_copy()` / `twin()`).
  - `HostList::transition()` executa um único lookup `host_copy(resource)?` e retorna `Option<(Arc<HostTexture>, u32)>`, removendo código `unsafe` de lifetime fabricado.
  - `host_resource()`, `twin_resource()` e `twin_plane_resource()` foram restritas a `#[cfg(all(windows, test))]`, impossibilitando regressão em código de produção.

### 2.5. Endurecimento de `texback` (`VICTORY_TEXTURE_BACK=1`) e contabilidade de VRAM (`texback.rs`, `resource.rs`, `shadow.rs`)
- **Causa-raiz:**
  1. `texback::record()` não validava sentinelas de falha do `GetCopyableFootprints` (`0` ou `u64::MAX`), slices vazios/incompatíveis, dimensões/row pitches zerados, texturas não-2D, MSAA ou depth-stencil.
  2. `resource::let_go_idle()` não verificava `twin.is_none()` e contabilizava `host.bytes` (`0` para texturas *tiled*) em `KINDS[3]` em vez de `tiled.given_bytes()`.
  3. `resource::room()` podia somar parcelas de orçamento sem saturação (`saturating_add`).
  4. `shadow::let_go_idle()` não verificava refcount COM `== 1` nos recursos auxiliares `card.staging` e `card.before` de janelas em VRAM.
- **Correção:**
  - Extraída `pub(crate) fn validate_footprints(total, footprints, rows) -> Option<u64>` em `texback.rs` e adicionadas validações explícitas em `texback::record()` (`TEXTURE2D`, `SampleDesc.Count <= 1`, sem `ALLOW_DEPTH_STENCIL`, limites de mip/slice).
  - `resource::texture_kind()` exclui explicitamente texturas depth-stencil (`flags & DEPTH == 0`).
  - `resource::let_go_idle()` exige `twin.is_none()` e contabiliza corretamente `given_bytes()` para texturas *tiled*; `resource::room()` usa `saturating_add`.
  - `shadow::let_go_idle()` checa refcount COM `== 1` em `card.staging` e `card.before`.
  - `host::vram_idle_ms` foi tornado `pub` e reexportado em `victory_gpu::vram_idle_ms` para cobertura direta em `/tests`.

### 2.6. Eliminação do crash intermitente `0xc0000005` nos testes paralelos de `victory-gpu` (`queue2.rs`)
- **Causa-raiz:** `queue2::tests::Warp::new` vazava `Second` via `Box::leak` e iniciava 3 threads de relógio (`second.clocked()`) por teste (15 threads soltas nos 5 testes de `queue2`) acessando `ID3D12Fence` no dispositivo WARP singleton durante o teardown de processo (`ExitProcess`), causando `STATUS_ACCESS_VIOLATION` (~1 em 5 execuções).
- **Correção:** Adicionados `#[cfg(test)] clocks: Mutex<Vec<JoinHandle<()>>>` e `Second::stop()` (fecha os canais e faz `join()` nas 3 threads), com `impl Drop for Warp` que drena as filas, chama `stop()`, libera `Box::from_raw(self.second)` e executa `CloseHandle(self.event)`.

---

## 3. Arquivos e Módulos Alterados

| Arquivo | Resumo da Alteração |
|---------|---------------------|
| `crates/victory-gpu/src/descriptor/host.rs` | `KeptResource` com retenção de `Arc<HostTexture>` e ordem segura de drop. |
| `crates/victory-gpu/src/host.rs` | `RETIRED` com watermarks 3-tupla (`can_bury`), `bury` no início de `sweep()`, `HostList::keep_texture`, `transition` sem TOCTOU, retenção em `present_now`, `vram_idle_ms` público, 2 testes unitários. |
| `crates/victory-gpu/src/queue2.rs` | `Lane::sent` atômico, `sent_marks()`/`completed_marks()`, `Second::stop()` + `Drop for Warp`, 1 teste unitário. |
| `crates/victory-gpu/src/tiles.rs` | Aposentadoria de `ID3D12Heap` vazio fora do lock de `POOL` via `host::retire`. |
| `crates/victory-gpu/src/list.rs` | Retenção de `Arc<HostTexture>` em `host_barrier` e comandos de cópia/resolve/clear; filtro D3D12 contra aliasing barriers em texturas *committed*. |
| `crates/victory-gpu/src/draw.rs` | Retenção de RTVs/DSVs em `State::set_targets` e migração para `host_copy()` / `Arc<HostTexture>`. |
| `crates/victory-gpu/src/texture.rs` | Migração de `alias()` para `host_copy()` e nova assinatura de `HostList::transition()`. |
| `crates/victory-gpu/src/queue.rs` | Migração de `send_behind()` e `present_now()` para `host_copy()`. |
| `crates/victory-gpu/src/resource.rs` | Restrição de `host_resource`/`twin_resource`/`twin_plane_resource` a `#[cfg(all(windows, test))]`, hardening de `let_go_idle`, `room`, `texture_kind`, e 3 testes unitários. |
| `crates/victory-gpu/src/shadow.rs` | Checagem de COM refcount em `card.staging`/`card.before` em `let_go_idle()` e aposentadoria via `retire()` em `exact()`. |
| `crates/victory-gpu/src/texback.rs` | `validate_footprints()` + validações D3D12 em `record()` + 1 teste unitário. |
| `crates/victory-gpu/src/lib.rs` | Reexport de `can_bury` e `vram_idle_ms` em `#[cfg(windows)]`. |
| `tests/Cargo.toml` & `tests/phase1_gpu_stability.rs` | Adição de `victory-gpu` ao crate `victory-tests` e 5 testes de integração da Fase 1 em `/tests`. |

---

## 4. Variáveis de Ambiente / Configurações

Nenhuma nova variável de ambiente foi introduzida; todas as correções ficam **ativas por padrão** por se tratarem de invariantes de segurança de memória e conformidade D3D12. Continuam válidas as variáveis existentes (`VICTORY_TEXTURE_BACK=1`, `VICTORY_QUEUE2=1`, `VICTORY_LEVELS_ON_DEMAND=1`, `VICTORY_TEXTURE_ROOM_PERCENT`, `VICTORY_CARD_ROOM_FOR_TARGETS_MB`).

---

## 5. Testes Adicionados (`victory-gpu` e `/tests`)

### Testes unitários em `crates/victory-gpu` (7 novos testes)
1. `host::retirement_tests::retirement_watermarks_require_direct_and_both_copy_lanes_to_complete`
2. `host::retirement_tests::vram_idle_ms_scales_for_12gb_rtx_4070_budget`
3. `queue2::tests::warp_lane_watermarks_advance_on_send_and_complete`
4. `texback::tests::validate_footprints_rejects_invalid_sentinels_and_accepts_pitched_slices`
5. `resource::tests::aliasing_and_uav_barriers_keep_host_texture_alive_until_list_reset`
6. `resource::tests::descriptor_slot_keeps_host_texture_arc_alive_after_resource_release`
7. `resource::tests::texture_kind_excludes_depth_stencil_textures`

### Testes de integração na suíte raiz `/tests/phase1_gpu_stability.rs` (5 novos testes)
1. `retirement_watermarks_gate_direct_and_copy_lanes_without_starvation`
2. `vram_idle_threshold_scales_for_12gb_rtx_4070_budget`
3. `barriers_and_render_targets_survive_early_title_resource_release`
4. `shader_visible_descriptor_heap_survives_early_texture_release_and_null_overwrite`
5. `title_memory_remapping_hooks_remain_safe_for_untracked_ranges`

### Comandos de execução
```powershell
cargo xtask policy
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --locked
```

---

## 6. Resultados de Verificação e Métricas

- **Status:** `Partially verified` (100% verificado em build, policy, clippy, testes unitários/integração D3D12/WARP e stress paralelo; pendente teste de sessão longa no jogo real até a disponibilidade do dump).
- **`cargo xtask policy`:** OK (0 violações).
- **`cargo clippy --workspace --all-targets --locked -- -D warnings`:** OK (0 avisos).
- **`cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`:** OK (0 avisos).
- **`cargo test --workspace --locked`:** **602 passed, 0 failed, 12 ignored** (+12 novos testes em relação ao baseline de 590 da Fase 0).
- **Stress de estabilidade paralela (`cargo test -p victory-gpu --lib --locked` × 5 consecutivas):** **5/5 aprovadas** (193 passed, 4 ignored em cada execução; 0 ocorrências de `0xc0000005`).

---

## 7. Incertezas e Limitações (`[INCERTEZA]`)

- `[INCERTEZA]` Embora todas as 8 falhas de tempo de vida, sincronização de filas, `texback` e validação D3D12 corrigidas nesta fase sejam causas reais e comprovadas no código (e reproduzidas/cobertas nos testes automatizados), **ainda não é possível afirmar empiricamente que não exista outra causa adicional no driver ou em algum shader específico durante sessões de 6 a 49 minutos de gameplay (Runs 276 e 277)** até que o dump do título esteja disponível para validação em tempo de execução com `VICTORY_D3D12_DRED=1` na RTX 4070 12 GB.
- `[INCERTEZA]` O ajuste fino das proporções de VRAM entre `VICTORY_CARD_WINDOWS_MB`, `VICTORY_CARD_BUFFERS_MB` e `VICTORY_TEXTURE_ROOM_PERCENT` na transição das primeiras salas para o mundo aberto depende de telemetria real (`VICTORY_CARD_ACCOUNTING=1` / `copystat`) com o dump do jogo.
