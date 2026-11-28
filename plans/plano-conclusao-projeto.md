# Plano Diretor de Engenharia e Conclusão do Projeto (`VIctory Fork` — Xbox Series para PC Windows)

> **Data de Criação:** 2026-11-25  
> **Hardware Alvo:** Intel Core i7-12700KF (20 threads) | NVIDIA RTX 4070 12GB | 32GB RAM | SSD 1TB (Windows 10/11 x64)  
> **Objetivo Final:** Executar o título de Xbox Series X nativamente no PC alvo de forma estável (sem `device removed`), com iluminação completa (incluindo áreas sombreadas / Ray Tracing) e desempenho jogável (~30 FPS constantes, eliminando os gargalos de CPU/GPU e os travamentos de streaming).

---

## 1. Instalações e Pré-Requisitos Necessários no PC Alvo

Antes de iniciar os ciclos de compilação, validação de shaders e execução do título no PC com **i7-12700KF + RTX 4070 12GB + 32GB RAM + SSD 1TB**, os seguintes componentes devem estar instalados e configurados:

### 1.1. Toolchain de Compilação e Sistema (Diagnóstico Real da Máquina)
1. **Rust Toolchain (`1.98.1-x86_64-pc-windows-msvc`) — [INSTALADO E VERIFICADO]:**
   - Gerenciado via `rustup` a partir do arquivo `rust-toolchain.toml` na raiz do projeto (`rustc 1.98.1` e `cargo 1.98.1` instalados e verificados nesta máquina, incluindo `rustfmt` e `clippy`).
2. **Visual Studio 2022 Build Tools (Workload C++) & Windows 10/11 SDK — [INSTALADO E VERIFICADO]:**
   - Instalado em `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools` com `Microsoft.VisualStudio.Workload.VCTools` (`--includeRecommended`).
   - Fornece o linker `link.exe`, bibliotecas de importação do Windows (`kernel32.lib`, `d3d12.lib`, `dxgi.lib`, `msvcrt.lib`) e a DLL `dxil.dll` do Windows SDK (usada por `victory translate --validate` e pelos testes do `victory-shader` para validar containers DXIL SM 6.6).
3. **Driver NVIDIA Game Ready / Studio Atualizado (RTX 4070 12GB):**
   - Suporte completo a Direct3D 12 Agility / Shader Model 6.6, Mesh Shaders e **Resizable BAR (`GPU Upload Heaps`)**.
   - Verificar no Painel de Controle da NVIDIA se **Resizable BAR** está habilitado na BIOS/placa-mãe (permite o uso de `VICTORY_WINDOW_UPLOAD=1` e melhora transferências para VRAM).
4. **Git para Windows + Hooks de Política de Assets — [INSTALADO E VERIFICADO]:**
   - Hook de pré-commit do repositório ativado com:
     ```powershell
     cargo xtask install-hooks
     cargo xtask policy
     ```

### 1.2. Configuração Crítica do Sistema Operacional (Memória Virtual / Pagefile)
- **Por que é obrigatório:** O título aloca ~23 a 24 GB de commit privado (~16 a 18.5 GB de working set em RAM física) além de ~4.8 a 5.7 GB de memória compartilhada com a RTX 4070. Em um PC com **32 GB de RAM**, o limite de commit do Windows pode ser atingido durante o carregamento do mundo, causando crash com **Windows Error 1455 (`ERROR_COMMITMENT_LIMIT`)**.
- **Ação necessária no Windows:**
  - Configurar o **Arquivo de Paginação (Pagefile)** no **SSD de 1 TB** com tamanho mínimo de **24.576 MB (24 GB)** e máximo de **32.768 MB (32 GB)** (garantindo pelo menos 56–64 GB de limite total de commit no Windows).

---

## 2. Arquivos Necessários e Estrutura de Diretórios

### 2.1. Arquivos Fora do Repositório (Dados do Usuário — Regra #1)
Para executar e testar o jogo completo, os arquivos do título devem residir **obrigatoriamente fora do repositório** (por exemplo, em `D:\victory-data\` ou `C:\victory-data\` no SSD de 1 TB):
- `game_dir`: Diretório contendo o dump próprio do título Xbox Series (`<titulo>.exe`, `MicrosoftGame.config`, `XboxBvhBuilder.dll`, `amd_fidelityfx_loader_xbox.dll`, `libhttpclient.gdk.dll`, `bink2scarlett.dll`, e arquivos de pacotes/shaders `.sgd5`).
- `cache_dir`: Diretório para dados derivados (imagens PE preparadas em `cache/images`, cache de shaders traduzidos em `cache/shaders`, biblioteca de pipelines D3D12 `host-pipelines.bin`). Padrão: `%LOCALAPPDATA%\victory\cache`.
- `data_dir`: Diretório para saves persistentes (`<title_id>/storage`), arquivos temporários (`<title_id>/temp`) e `crashes.log`. Padrão: `%LOCALAPPDATA%\victory\data`.

### 2.2. Arquivos de Configuração e Governança na Raiz do Projeto
| Arquivo / Pasta | Papel no Projeto | Status |
|-----------------|------------------|--------|
| `victory.toml` | Configuração local (git-ignored) criada a partir de `victory.example.toml` apontando para `game_dir`, `cache_dir` e `data_dir`. | Configurado localmente (não commitado) |
| `README.md` | Documentação principal e diário de progresso/runs do projeto. | Existente (atualizar a cada feature) |
| `description.md` | Base consolidada da arquitetura, hardware alvo e estado técnico do projeto. | Criado na raiz |
| `AGY.md` | Regras de engenharia e qualidade de código para todas as implementações. | Existente |
| `/plans/` | Pasta contendo este plano diretor e subpasta `/plans/documentacao/`. | Criada |
| `/plans/documentacao/` | Pasta onde cada nova funcionalidade terá seu arquivo `.md` técnico dedicado. | Criada |
| `/tests/` | Pasta raiz da suíte de testes de integração do workspace (além de `tests/fixtures/hle-probe`). | Existente (expandir a cada feature) |

---

## 3. Diagnóstico da Estrutura de Testes (`/tests`) e Adequação às Diretrizes

Uma das diretrizes centrais do projeto determina:
> *"Sempre que você criar, editar ou implementar uma nova funcionalidade, crie o teste para ela e adicione ao Suite de Testes dentro da pasta `/tests` na raiz do projeto."*

### Como o Cargo Workspace lida com `/tests` atualmente:
- Hoje, o `Cargo.toml` da raiz define um `[workspace]` virtual (`members = ["crates/*", "apps/*", "xtask"]`, `exclude = ["tests/fixtures"]`).
- Em um workspace virtual puro do Cargo (sem seção `[package]` no `Cargo.toml` raiz), arquivos `.rs` colocados diretamente em `/tests/*.rs` **não são compilados automaticamente** pelo `cargo test --workspace` a menos que:
  1. Exista um crate membro de testes de integração (por exemplo, registrar um crate `victory-tests` apontando para `tests` ou incluir `tests` como membro do workspace com um `tests/Cargo.toml`), **OU**
  2. Os testes em `/tests` sejam referenciados via atributo `#[path = "..."]` / integrados em um pacote de suíte na pasta `/tests`.
- **Passo 0 do nosso plano de implementação:** Estruturar `/tests` como um crate membro do workspace (`tests/Cargo.toml`, mantendo `tests/fixtures` excluído) para que todo arquivo de teste criado dentro de `/tests/*.rs` seja automaticamente executado por `cargo test --workspace` e validado pelo `cargo clippy --workspace --all-targets`.

---

## 4. Roteiro Passo a Passo (Fases de Execução) para Concluir o Projeto

O plano de execução está dividido em **7 Fases Sequenciais e Verificáveis**, ordenadas por impacto em estabilidade, desempenho (rumo aos 30 FPS no i7-12700KF + RTX 4070 12GB) e fidelidade visual (iluminação completa).

```mermaid
flowchart TD
    F0["Fase 0: Ambiente, Suíte /tests e Baseline no i7-12700KF + RTX 4070"] --> F1["Fase 1: Estabilidade de VRAM e Correção de Device Removed"]
    F1 --> F2["Fase 2: Otimização de CPU (Submit Thread, Lazy Copy-Back e Absent Cache)"]
    F2 --> F3["Fase 3: Eliminação de Stutters de Streaming (xmem::map_alias e DirectStorage)"]
    F3 --> F4["Fase 4: Otimização de GPU (Shaders WIDE fix, Hash/Compare 64-lanes, Indirect Clamp)"]
    F4 --> F5["Fase 5: Iluminação Completa e Ray Tracing (XboxBvhBuilder + 5 Shaders Shadow-Mask)"]
    F5 --> F6["Fase 6: Consolidação de Defaults, Limpeza de Lints e Validação Final 30 FPS"]
```

---

### FASE 0: Preparação do Ambiente, Correção do Baseline de CI/Testes e Suíte `/tests` — [CONCLUÍDA]
**Objetivo:** Deixar `cargo test --workspace --locked`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` e `cargo xtask policy` 100% verdes, e estruturar `/tests` como membro oficial do workspace.

1. **Ambiente e Toolchain — [CONCLUÍDO]:**
   - `rustc 1.98.1`, `cargo 1.98.1`, Visual Studio 2022 Build Tools (`link.exe`), Windows 11 SDK (`10.0.26100.0` / `dxil.dll`) e git hooks (`cargo xtask install-hooks`) instalados e verificados.
2. **Correção das 2 Falhas Pré-Existentes e dos 11 Avisos do Clippy — [CONCLUÍDO]:**
   - **Falha 1 (`xtask` asset policy):** `diagnostics/timing-run-2026-11-25.txt` recortado para `373.481 bytes` (< 512 KiB), preservando o cabeçalho de inicialização e as últimas 1.200 linhas de métricas de mundo.
   - **Falha 2 (`victory-gpu` indirect test):** Corrigida a condição de corrida entre os 2 thread groups no adaptador WARP em `indirect::tests::warp_budget_saturates_without_wraparound_and_preserves_draw_fields` (`crates/victory-gpu/src/indirect.rs`).
   - **Avisos do Clippy (`victory-gpu`):** Corrigidos todos os 11 lints em `resource.rs`, `fpsbox.rs`, `draw.rs`, `pipeline/library.rs`, `queue.rs`, `shadow.rs`, `watch.rs` e `indirect.rs`.
3. **Estruturação da Suíte de Testes Raiz (`/tests`) — [CONCLUÍDO]:**
   - Criado o pacote `victory-tests` em `tests/Cargo.toml`, `tests/suite.rs` e `tests/phase0_baseline.rs`, integrado ao workspace em `Cargo.toml`. Documentação registrada em `plans/documentacao/fase0-baseline-e-suite-de-testes.md`.
4. **Configuração Local e Warm-up de Shaders:**
   - `victory.toml` configurado localmente fora do repositório e verificado com `cargo run -p victory -- config` e `cargo xtask policy`.
   - Warm-up prévio de shaders pronto para execução com `cargo run --release -p victory -- translate --warm all --jobs 20`.

---

### FASE 1: Estabilidade da GPU (Prevenção de `DXGI_ERROR_DEVICE_REMOVED`) e Gestão de VRAM (12 GB) — [CONCLUÍDA EM CÓDIGO E TESTES]
**Objetivo:** Eliminar as perdas de dispositivo (`device removed`) observadas após 6 a 49 minutos de jogo (Runs 276 e 277) quando `VICTORY_TEXTURE_BACK=1` e o `sweep` de texturas estão ativos.

1. **Auditoria de Ciclo de Vida no Read-Back de Texturas, Descritores, Barreiras e Filas (`crates/victory-gpu`) — [CONCLUÍDO]:**
   - Sincronizado `host::retire()` / `bury()` com watermarks 3-tupla `(direct, up, down)` cobrindo direct queue e ambas as lanes de `queue2.rs` (`can_bury()`), drenando aposentadorias no início de `sweep()`.
   - Protegido `HostHeap::kept` com `KeptResource` (`Arc<HostTexture>`), evitando drop prematuro de `Tiled`/`ID3D12Heap`; retidas texturas em `HostList::keep_texture` para barreiras UAV, `OMSetRenderTargets` e `Host::present_now()`; bloqueadas aliasing barriers ilegais em recursos *committed* do host (`E_INVALIDARG` no `Close()`); eliminadas referências `&'a ID3D12Resource` sem guarda em produção; aposentados heaps vazios em `tiles::give_back()` e `Arc<Shadow>` em `shadow::exact()`.
   - Endurecidos `texback::record()` (`validate_footprints`) e `resource::texture_kind()` (exclusão de depth-stencil/MSAA/não-2D), além da eliminação do crash de teardown paralelo `0xc0000005` em `queue2::tests::Warp`.
2. **Proteção de Orçamento de VRAM na RTX 4070 (12 GB / ~10.2 GB Budget) — [CONCLUÍDO EM CÓDIGO; TUNING EM MUNDO ABERTO PENDENTE `[INCERTEZA]`]:**
   - Endurecidos `resource::let_go_idle()` (`twin.is_none()`, contabilização real de `given_bytes()` para texturas *tiled*), `resource::room()` (`saturating_add`) e `shadow::let_go_idle()` (checagem de COM refcount em `card.staging`/`card.before`), com cobertura de `vram_idle_ms` para o orçamento de 10,2 GiB da RTX 4070.
   - `[INCERTEZA]` O ajuste fino empírico das proporções de `VICTORY_CARD_WINDOWS_MB`/`VICTORY_CARD_BUFFERS_MB` e a validação em sessão longa de 49 minutos serão concluídos assim que o dump do jogo estiver disponível.
3. **Entregáveis da Fase 1 — [CONCLUÍDOS]:**
   - Código em `crates/victory-gpu/src/{host.rs, queue2.rs, descriptor/host.rs, list.rs, draw.rs, resource.rs, tiles.rs, shadow.rs, texback.rs, texture.rs, queue.rs, lib.rs}`.
   - 7 testes unitários em `victory-gpu` + 5 testes de integração em `tests/phase1_gpu_stability.rs` (`602 passed, 0 failed, 12 ignored`; `5/5` stress paralelo sem `0xc0000005`).
   - Documentação em `plans/documentacao/estabilidade-vram-e-retire.md`.

---

### FASE 2: Otimização da Thread de Submissão e Redução do Tráfego CPU↔GPU — [CONCLUÍDA E VERIFICADA AO VIVO]
**Objetivo:** Reduzir o tempo da thread de submissão (atualmente o principal limitador de frame em ~78–101 ms/frame, deixando a RTX 4070 ociosa de 31 a 41 ms por frame).

1. **Copy-Back Seletivo por Página de 64 KiB (`crates/victory-gpu/src/{shadow.rs, host.rs, backreads.rs, watch.rs, inplace.rs}`) — [CONCLUÍDO; MANTIDO OPT-IN / EXPERIMENTAL]:**
   - `backreads.rs` habilitado em todos os builds Windows com `SelectivePageMap` (`VICTORY_SELECTIVE_BACK=1|alt`) por página de 64 KiB, rastreamento de escritas reais (`real_written`, `g.opened`, `writing_own_fallback`, `on_copy_stale`) e rebuild atômico do bitmap `TRACKED`.
   - Testado em 5 sessões reais (~35+ min): atingiu 420 promoções (`stale_w` 2.317 → 29), mas 411/420 foram rebaixadas por views dinâmicas sobrepostas em transição de cena (com leve artefato transitório sem flush síncrono VRAM→RAM), e `VICTORY_BACK_READS=1` revelou que ~49% (~24,5 MB/frame) do copy-back vive em heaps privados `MEM_WRITE_WATCH` (oportunidade futura sem risco especulativo). Mantido **desligado por padrão (opt-in)**.
2. **Cache de Blocos Não Mapeados Baseado em Eventos (`VICTORY_ABSENT_ONCE` em `crates/victory-gpu/src/watch.rs` e `xmem.rs`) — [CONCLUÍDO E VERIFICADO AO VIVO]:**
   - Validado em 5 sessões reais no PC alvo: **0** perguntas redundantes ao Windows vs **98,6M+** blocos respondidos do cache (**100,00% de hit rate**, 0 artefatos).
3. **Ajuste Fino de Threads para o Intel i7-12700KF (`crates/victory-gpu/src/{framelog.rs, spread.rs}` e `crates/victory-hle/src/modules/dstorage.rs`) — [CONCLUÍDO E VERIFICADO AO VIVO]:**
   - Validado em 5 sessões reais no PC alvo: `workers=4 total_logical=20 slow_cores=4 ok=true`; vazamento para E-cores: **0,00%** em todas as amostras.
4. **Entregáveis da Fase 2 — [CONCLUÍDOS]:**
   - Código em `crates/victory-gpu/src/{watch.rs, backreads.rs, shadow.rs, host.rs, inplace.rs, framelog.rs, spread.rs, lib.rs}` e `crates/victory-hle/src/modules/{dstorage.rs, xmem.rs}`.
   - 12 testes unitários nos crates + 4 testes de integração em `tests/phase2_submit_and_threads.rs` (**618 passed, 0 failed, 12 ignored**).
   - Documentação completa com métricas reais das 5 sessões em `plans/documentacao/otimizacao-submit-thread-e-copyback.md`.

---

### FASE 3: Eliminação dos Stutters de Streaming (~420–490 ms) em `xmem::map_alias` — [CONCLUÍDA E VERIFICADA AO VIVO]
**Objetivo:** Reduzir os picos de ~198–243 ms (pico > 2.000 ms) gastos em `CopyPageMappingsBatchX` (`xmem::map_alias`), eliminar a contenção de TLB nas leituras DirectStorage e proteger o orçamento de upload de texturas em mundo 3D.

1. **Rastreamento $O(1)$ de Aliases, Views Persistentes e Mapeamento em Lote (`crates/victory-hle/src/modules/{xmem.rs, d3d12x.rs}` e `crates/victory-gpu/src/{inplace.rs, watch.rs, backreads.rs, resource.rs, queue.rs}`) — [CONCLUÍDO E VERIFICADO AO VIVO]:**
   - Migrados `xmem::Physical::shown` e `inplace::Views::pages` de `Vec<usize>` para `HashSet<usize>` ($O(54.855) \to O(1)$ na remoção de páginas compartilhadas) e adicionado `inplace::pages_of_bounded()` + checagem de tamanho antes de clonar em `write_own`.
   - Implementadas views persistentes por seção `SEC_RESERVE` (`Section::persistent`, opt-out `VICTORY_XMEM_PERSISTENT_VIEW=0`) e bitmap atômico `committed` para `write_physical` / `page_window` (verificada coerência `MEM_COMMIT` + `VirtualProtect` cross-view no Windows 11).
   - Implementado `xmem::map_alias_batch` conectado a `queue::copy_page_mappings` (`AliasOp::{Map, Repeat, Unmap}`): chunks de 64 páginas por lock, unmap→map imediato por página + `exact_single` no modo padrão 1 pág/view, notificação `title_memory_remapped` estritamente pós-`MapViewOfFile3`, e `VICTORY_REMAP_COALESCE=1|alt` mantido experimental/desligado após o teste A/B comprovar que multi-página é mais lento (`298,8` vs `269,2 ms`), gera 63 fallbacks `os error 487` e eleva faults `plaincopy` em +22%.
2. **Orçamento Cumulativo e Suavização de Upload de Texturas (`crates/victory-gpu/src/{draw.rs, lib.rs}`) — [CONCLUÍDO E VERIFICADO AO VIVO]:**
   - Adicionado acumulador de tempo por frame `SPENT_US` em `heap_textures` e suavização opt-in `VICTORY_TEXTURE_SMOOTH_MS=<ms>` (`texture_stage_budget`), preservando sempre o catchup `3×` de backlogs de entrada de cena (`due_len >= 1024`).
3. **Entregáveis e Métricas ao Vivo da Fase 3 — [CONCLUÍDOS]:**
   - 3 sessões reais (~26 min, 0 crashes/device losses): frames longos reduzidos de **407,8–472,8 ms** para **269,2–317,8 ms (-22% a -43%)**, locks `remapping` em **-83% a -85%** (`662–773 -> 112,4`/frame, espera máx. `3,8 ms`) e frames usuais em **94,7–103,1 ms** (`submit 77,3–82,6 ms`). Na Rodada 3, `VICTORY_PAGE_WRITES=1` reenviou `15.098` slots pós-escrita DirectStorage (`tex=7,0 ms`, `145.623` texturas enviadas) e eliminou os rostos pretos (`[INCERTEZA: pontos coloridos pontuais permaneceram em 2 rostos isolados sob alta rotatividade de VRAM]`).
   - 4 testes unitários (`xmem`, `inplace`, `draw`) + 2 testes de integração em `tests/phase3_streaming_and_xmem.rs` (**624 passed, 0 failed, 12 ignored**).
   - Documentação completa com resultados das 3 sessões em `plans/documentacao/otimizacao-streaming-xmem.md`.

---

### FASE 4: Otimização de Tempo de GPU (Shaders, Hash/Compare e Indirect Draws) — ✅ CONCLUÍDA E VERIFICADA AO VIVO (2026-11-26)
**Objetivo:** Reduzir o tempo de execução na RTX 4070 (tanto nas listas internas da camada quanto nos comandos do próprio título).

1. **Correção do Passe `WIDE` (Bit 64 de `VICTORY_SHADER_OPT` em `crates/victory-shader/src/emit/{bitcode/opt.rs, shader.rs, mod.rs}`):** ✅
   - Implementados `wide_raw_load_trim()` e `Module::trim_wide_raw_loads()` logo após `drop_dead()` (com `opt::WIDE` incluído no filtro de passes em `shader.rs`), encolhendo toda chamada `dx.op.rawBufferLoad.*` raw (`opcode 139`, `elementOffset = undef`) para sua máscara contígua viva (`1`, `3`, `7` ou `15`) e deslocando endereço/extracts quando há dwords mortas iniciais. Validado via `dxil.dll` + WARP e ao vivo na RTX 4070 (`3.042` shaders traduzidos com `VICTORY_SHADER_OPT=127`, iluminação interna melhorada e zero regressões; tempo de GPU do jogo caiu `-5,0 ms` em cenas pesadas).
2. **Paralelização dos Shaders Internos de `send-and-hash` e `compare` (`crates/victory-gpu/src/host.rs`):** ✅
   - Implementado `CARD_COMPARE_WIDE` (**64 threads por bloco de 64 KiB**, leituras coalescidas de 1 KiB com redução `groupshared` não-comutativa, `VICTORY_CARD_HASH_WIDE=1` padrão, `0` legado) e loteamento de `CopyBufferRegion` → 1 `ResourceBarrier` → dispatches paralelos na `sync list`. Validado em WARP e ao vivo na RTX 4070: `send-and-hash` **-74,5%** (`18,82 -> 4,80 ms`) e `compare` **-65,5%** (`5,31 -> 1,83 ms`), reduzindo o tempo total de GPU em **-35,5% a -36,4%** (`53,0 -> 34,2 ms` normal; `68,7 -> 43,7 ms` pesado) e deixando a GPU ociosa `51,1–73,2 ms` (gargalo agora 100% CPU `submit thread`).
3. **Expansão do `VICTORY_INDIRECT_GATHER` e Telemetria/Limites de `Dispatch` > 65.535 (`crates/victory-gpu/src/{draw.rs, list.rs, indirect.rs, host.rs}`):** ✅
   - Eliminados falsos `gather_close()` em dispatches/draws descartados (`107–400`/frame do BVH builder) ou read-only; implementado corte preguiçoso multi-segmento (`VICTORY_INDIRECT_GATHER_SPLIT=1` padrão, `should_cut_for_gather`, `MAX_GATHER_CUTS = 8`) via `list::maybe_cut_for_gather()`. Validado ao vivo: `Gathered` saltou **+182%** (`504 -> 1.420`/frame) e `"the list had stopped gathering"` caiu **-73,6%** (`710,9 -> 187,8`/frame, `8,5–15,4` cuts/frame).
   - Restaurada telemetria GPU-side em `budget[3..=4]` (`indirect.rs`, `host.rs`, `compute_dispatch_x_chunks`), confirmando ao vivo **`0,33–1,67`/frame** pedindo **`86.800–96.864` grupos em X** (truncados legalmente em `65.535` sem remodelagem inválida em Y).
4. **Análise Empírica e Instrumentação dos Slots de Pipeline `slot=0x218` e `slot=0x1c8` (`crates/victory-gpu/src/{device.rs, root.rs}`):** ✅
   - Confirmado ao vivo via `root::blob_len_if_root()` (`root_sig_bytes=Some(1304)` em `0x218`, `Some(1328)`/`Some(112)` em `0x1c8`) que `description[0]` é `ID3D12RootSignature` seguido de blobs pré-compilados de hardware/ISA GFX10 (não DXIL) e que retornar `E_NOTIMPL` com `*out = null` aciona o fallback DXIL padrão do título com **0 draws/frame descartados por pipeline nulo** em mundo 3D (`[INCERTEZA]` nos sub-blobs privados de hardware). Exposto `device::unknown_pipeline_calls()`.
5. **Entregáveis da Fase 4:** ✅
   - Código em `crates/victory-shader/src/emit/{bitcode/opt.rs, shader.rs, mod.rs}` e `crates/victory-gpu/src/{host.rs, draw.rs, list.rs, indirect.rs, device.rs, root.rs, lib.rs}`.
   - 11 novos testes (3 unitários em `victory-shader`, 3 em `victory-gpu` + 5 de integração em `tests/phase4_gpu_opt.rs`, workspace: **635 passed, 0 failed, 12 ignored**).
   - Documentação completa com benchmarks ao vivo da RTX 4070 em `plans/documentacao/otimizacao-gpu-shaders-e-indirect.md`.

---

### FASE 5: Iluminação Completa em Áreas Sombreadas (Ray Tracing End-to-End) — ✅ IMPLEMENTADA E VALIDADA OFFLINE NA RTX 4070 (2026-11-26; `[INCERTEZA]` validação ao vivo pendente)
**Objetivo:** Ativar a iluminação indireta (bounce light, probes) e sombras ray-traced de lâmpadas e sol para eliminar as áreas pretas nas sombras (`docs/fork-ray-tracing.md`).

1. **Tradução e Criação de Todos os 52 Pipelines do `XboxBvhBuilder.dll` (`crates/victory-shader/src/emit/uniform.rs`):** ✅
   - Implementada análise de uniformidade por console-wave em ponto fixo decrescente (`lane_uniform` + `branch_regions`), reconhecendo `ThreadIdInGroup(0) >> log2(wave)`, `ds_read*` em endereço uniforme, predicados `v_cmp*`/`v_cmpx*` e loops wave-uniformes sem barreiras de grupo (com `suspect_s` evitando auto-provas circulares).
   - Validado offline com `victory translate --validate --pipelines` (`VICTORY_HOST_MAX_WAVE=32`): **52 de 52** programas compute emitidos, **52 validados** no `dxil.dll` e **52 pipelines D3D12 criados** na RTX 4070, satisfazendo a trava *all-or-none* de `VICTORY_BVH_BUILDER=1`.
2. **Tradução dos 5 Programas Restantes de Shadow-Mask Trace (`crates/victory-shader/src/emit/{shader.rs, mod.rs, lower.rs}`, `crates/victory-gpu/src/{descriptor/host.rs, pipeline/host.rs, draw.rs}`):** ✅
   - Adicionado o root SRV `SLOT_VIEW_ADDRESSES = 252` (`HostHeap::view_addresses` + `view_title_address` cobrindo buffers e `RAYTRACING_ACCELERATION_STRUCTURE`) para descritores dinâmicos de `RootType::ResourceHeap` lidos pelo endereço raw de 40 bits.
   - Estendido `mask_dword()` e `widen()` para suportar `MASK_ELSEWHERE` em compute nativo `wave32` com zero barreiras.
   - Validado offline com `victory translate --validate --pipelines` (`VICTORY_HOST_MAX_WAVE=32`): **5 de 5** programas de shadow-mask emitidos, **5 validados** no `dxil.dll` e **5 pipelines D3D12 criados** na RTX 4070 (**64/64** `image_bvh*` = 100%).
3. **Mapeamento Limitado, Copy-Back Seguro em Relay, Resync Pós-Quarentena e Endurecimento `EXEC` (`crates/victory-gpu/src/{memory.rs, shadow.rs, inplace.rs, pipeline.rs, draw.rs, lib.rs}`, `crates/victory-shader/src/{structure.rs, emit/lower.rs}`, `crates/victory-hle/src/modules/xmem.rs`):** ✅
   - `should_bulk_refresh()` validado ao vivo (Rodada 4): `copies` **-44%** (`90,6–125,5 -> 49,7–69,8 ms`), `usual frame` em **`110–139 ms`**; Rodada 5 validou `DEFAULT_MAX_COPIES = 960` (`883/960`), `4,1 GB` de commit livre e `0` passes sem espaço de VRAM (`+1,0 GB` VRAM para texturas).
   - **Rodadas 7–9 (estabilidade 17 min 0 crashes ✅ + eliminação do vazamento `card.before`, reciclagem de janelas/RAM e balanceamento VRAM `1280/256 MB`):** a Rodada 7 validou **17 minutos completos com 0 crashes** em modo GPU-only BVH (`DEFAULT_RAW_WRITEBACK = false`) e reduziu o tempo de GPU em **-70%** (`234–330 -> 57–90 ms`); a Rodada 8 confirmou a queda do frame time para ~`250 ms` (~`4,5 FPS`, 0 crashes) com `merge_piece` SIMD, mas o log isolou as 3 causas-raiz corrigidas na **Rodada 9**: (1) **rehash pós-quarentena de `card.before` + isolamento de listas/lotes (`draw.rs`, `list.rs`, `host.rs`)** — `QUARANTINED_STORES`, `maybe_cut_for_quarantine()`, `partition_quarantine_batches()` e uma lista GPU de rehash (`CARD_COMPARE_WIDE` modo `0`) atrás de listas em quarentena eliminam o vazamento de `+800–1.100` peças/frame (`102,7–152,6 MB` vs `58–81 MB` na Fase 4) de escritas BVH sobre buffers `card.is_some()` (causa real dos artefatos esticados e cabeças invisíveis); (2) **reciclagem de janelas não mapeadas (`CopySlotPool` + `reclaim_unmapped` + `null_raw_uav_at`), `should_premap_root_views(is_builder)` e `DEFAULT_MAX_COPIES = 896` (`memory.rs`, `draw.rs`, `host.rs`)** — eliminam o pinning permanente de `1.738` janelas soltas de 4 MiB (`7.076 MB`) que levava a RAM a 99% de 32 GB e até 10 GB de swap; (3) **`VICTORY_CARD_WINDOWS_MB="256"` com `VICTORY_CARD_BUFFERS_MB="1280"`** nos launchers locais, devolvendo as 64 janelas soltas mais quentes à VRAM (atacando `all other lists 156–168 ms`) mantendo `~1,25 GB` livres para texturas.
4. **Validação ao Vivo — Etapa 1 (Quarentena ✅) e Etapa 2 (Modo Completo — Rodada 9 `[INCERTEZA]` ⏳):**
   - **Rodadas 3–8:** **17 minutos completos com 0 crashes** na Rodada 7 e melhora de frame time para ~`250 ms` (~`4,5 FPS`) na Rodada 8; causas-raiz definitivas dos artefatos esticados/cabeças invisíveis (vazamento `card.before`), estouro de RAM/swap (`1.738` janelas pinadas) e tempo de GPU (`CARD_WINDOWS_MB=0`) corrigidas na Rodada 9.
   - **Etapa 2 (Rodada 9, pendente de reexecução pelo usuário):** `run-phase5-full.ps1` pronto para validar fim dos artefatos esticados e cabeças invisíveis (`fetched` caindo de `1.649–2.428` para `~950–1.350` peças), queda de RAM/swap via `CopySlotPool`, GPU mais rápida com `1280/256 MB` e 0 crashes.
5. **Entregáveis da Fase 5:** ✅
   - Código em `crates/victory-shader/src/{structure.rs, emit/{uniform.rs, shader.rs, mod.rs, lower.rs, wave64_tests.rs}}`, `crates/victory-gpu/src/{memory.rs, shadow.rs, inplace.rs, descriptor/host.rs, pipeline.rs, pipeline/host.rs, draw.rs, list.rs, host.rs, lib.rs}`, `crates/victory-hle/src/modules/xmem.rs` e `apps/victory/src/translate.rs`.
   - 24 novos testes (7 em `victory-shader` incluindo 4 executados no hardware RTX 4070, 10 em `victory-gpu` + 7 de integração em `tests/phase5_ray_tracing.rs`; workspace: **659 passed, 0 failed, 12 ignored**).
   - Documentação completa em `plans/documentacao/ray-tracing-e-iluminacao.md`.

---

### FASE 6: Consolidação de Switches Padrão, Limpeza de Código e Fechamento
**Objetivo:** Tornar padrão (on by default) todas as otimizações comprovadas como seguras e benéficas, limpar os lints temporários do `Cargo.toml` e entregar o projeto pronto.

1. **Promoção de Switches Validados para Default:**
   - Promover os switches do conjunto Run 279+ que passaram nos testes de estabilidade e regressão visual para ficarem ativos por padrão (sem exigir dezenas de variáveis de ambiente manuais).
2. **Higienização de Código e Lints (`Cargo.toml`):**
   - Adicionar os comentários `// SAFETY:` nos 11 blocos `unsafe` pendentes em `victory-gpu` e reativar `undocumented_unsafe_blocks = "warn"` e os lints de estilo do Clippy.
3. **Bateria Final de Verificação:**
   - `cargo test --workspace --locked`
   - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
   - `cargo xtask policy`
   - Teste de sessão longa no PC `i7-12700KF + RTX 4070 12GB + 32GB RAM`.

---

## 5. Checklist Obrigatório para Cada Tarefa / Funcionalidade (Governança)

Para **toda** tarefa de criação, edição ou implementação de funcionalidade a partir deste plano:
1. [ ] Seguir estritamente os princípios de `AGY.md` (mudanças cirúrgicas, simplicidade, verificação real).
2. [ ] Criar o teste automatizado da funcionalidade e adicioná-lo à suíte em `/tests`.
3. [ ] Criar a documentação técnica da funcionalidade em `/plans/documentacao/<nome-da-funcionalidade>.md`.
4. [ ] Atualizar `README.md` e `description.md` refletindo as alterações realizadas.
5. [ ] Executar `cargo test --workspace`, `cargo clippy --workspace --all-targets --all-features` e `cargo xtask policy`.
6. [ ] Efetuar `git commit` (e `git push` quando aplicável) para o GitHub.
