# Descrição Técnica e Estado Atual do Projeto (`TTA-TonyTheftAuto` / `VIctory Fork`)

> **Última atualização:** 2026-12-12  
> **Base de código analisada:** Commit `5f7a034` (Fases 0–5 + Fundação Fase A `916b118` + Blueprint Mestre aprovado em `plans/arquitetura-e-modelagem.md`)  
> **Propósito deste documento:** Servir como base de conhecimento técnico permanente para todas as sessões futuras de engenharia de porting, otimização e correção de bugs.

---

## 1. Visão Geral do Projeto

Este repositório é um fork em desenvolvimento ativo do **[VIctory](https://github.com/Marvisak/VIctory)** (licenciado sob `GPL-3.0-or-later`), uma camada de compatibilidade e tradução de alto desempenho escrita em **Rust (Edition 2024, Toolchain `1.98.1-x86_64-pc-windows-msvc`)** que executa nativamente no Windows 10/11 (x86-64) um título de **Xbox Series X|S** a partir dos arquivos fornecidos localmente pelo usuário.

### Como a camada funciona em alto nível:

1. **Execução Nativa de Código CPU (`victory-pe` + `victory-loader`):** Como o Xbox Series X|S utiliza uma CPU AMD Zen 2 (x86-64) e arquivos PE32+, o código de máquina do executável principal e das DLLs do título roda **sem tradução binária** dentro do próprio processo do `victory.exe`. O loader gera uma cópia preparada do PE (marcada como DLL, sem entry point automático e com TLS estático redirecionado), carrega-a via loader do Windows e vincula manualmente todas as importações.
2. **Emulação de Instruções Exclusivas do Console (`victory-loader::console_insn`):** Instruções suportadas pelo AMD Zen 2 do console, mas ausentes em CPUs Intel (`clzero`, loops de `clzero` de 12 e 15 bytes, `monitorx`, `mwaitx`, `rdpru`, `rdpid`, `clwb`, `extrq`, `insertq`), são interceptadas via _Vectored Exception Handler_ (`STATUS_ILLEGAL_INSTRUCTION`) e emuladas (ou substituídas por `NOP` in-place no caso de `clwb`).
3. **High-Level Emulation das APIs do Sistema Xbox (`victory-hle`):** Implementa as DLLs exclusivas do sistema Xbox (`xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll`, `XCRDAPI.dll` / DirectStorage, `gameinput.dll`, `apu.dll`, `acp.dll`, etc.) e aplica uma política estrita (`HostPolicy`) para repassar apenas API sets seguros do Windows (`System32`), reescrevendo caminhos de drives virtuais do console (`G:\` para o pacote do jogo, `T:\` para temporários, `Z:\` para persistent local storage).
4. **Tradução de D3D12.X para D3D12 Host (`victory-gpu`):** Intercepta chamadas monolíticas do Direct3D 12.X do console (mantendo os limites de _put pointer_ inline em zero para forçar chamadas de método), gerencia a diferença entre a **memória unificada do console** e a **memória separada (RAM vs. VRAM) do PC** por meio de `MEM_WRITE_WATCH`, page guards (`PAGE_READONLY` sobre múltiplas views de páginas físicas), cópias em VRAM com hash/compare via compute shaders na GPU, e read-back de texturas/buffers escritos por shaders.
5. **Recompilador de Shaders GFX10 → DXIL SM 6.6 (`victory-shader`):** Extrai binários nativos AMD RDNA2 (ISA GFX10) embutidos nos containers DXBC/XDAT e arquivos `SGD5`, converte para SSA IR, remove máscaras `EXEC` (estruturizando o controle de fluxo por lane), rastreia descritores bindless (`ResourceDescriptorHeap[]` / `SamplerDescriptorHeap[]`) e endereços raw de 40 bits, adapta programas `wave64` para GPUs `wave32`, aplica passes de otimização (`DEAD`, `FOLD`, `REUSE`, `FACTS`, `LOADS`, `FIRST`) e emite containers DXIL Shader Model 6.6 validados e cacheados em disco.

---

## 2. Regra #1: Política Estrita de Assets (`docs/asset-policy.md`)

**Nenhum arquivo, código, shader, textura, captura de tela ou dado derivado do jogo pode jamais ser armazenado ou commitado no repositório.**

- **Verificação estática (`cargo xtask policy`):** Executada pelo hook `.githooks/pre-commit` e pela suíte de testes (`repository_passes_policy`). Opera como _allowlist_:
    - Extensões permitidas: `rs`, `toml`, `md`, `txt`, `lock`, `yml`, `yaml`, `json`, `hlsl`, `hlsli`, `ps1`, `cmd`, `sh`.
    - Nomes permitidos: `.gitignore`, `.gitattributes`, `.editorconfig`, `.victory-root`, `pre-commit`, `LICENSE`, `LICENSE-MIT`, `LICENSE-APACHE`.
    - Tamanho máximo por arquivo: **512 KiB** (`MAX_FILE_SIZE = 524_288`).
    - Corrida máxima de caracteres alfanuméricos/hex/base64 contíguos: **512 caracteres** (`MAX_ENCODED_RUN = 512`).
    - Assinaturas binárias proibidas (`MZ`, `DXBC`, `DDS `, `RIFF`, `BC\xC0\xDE`, `PDB`, `PK`, `7z`, etc.) e proibição de bytes `NUL`.
    - Única exceção autorizada: `crates/victory-formats/src/bcpack-tables.bin` (~78 KB de tabelas constantes do formato de compressão de texturas BCPack).
- **Verificação em tempo de execução (`victory_core::ensure_outside_repo`):** Qualquer diretório de jogo (`game_dir`), cache (`cache_dir`) ou dados (`data_dir`) configurado em `victory.toml` ou variáveis de ambiente é rejeitado se estiver dentro da árvore do repositório (identificada pelo arquivo `.victory-root`).

---

## 3. Especificações do PC Alvo vs. Ambiente de Referência do Fork

| Componente               | PC Alvo do Projeto (Usuário)                                                                                                | PC de Referência dos Logs (Runs 253–279)                                                            | Impacto Técnico no Porting                                                                                                                                                                                                                                                                                                          |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Processador (CPU)**    | **Intel Core i7-12700KF** (Alder Lake: 8 P-cores / 16 threads + 4 E-cores / 4 threads = **20 processadores lógicos**, AVX2) | Intel Core i7-14700KF (Raptor Lake: 8 P-cores / 16 threads + 12 E-cores = 28 processadores lógicos) | Ambos são CPUs híbridas Intel (sem `clzero`/`monitorx`/`mwaitx` nativos). O i7-12700KF possui os mesmos 8 P-cores (16 threads rápidas) onde rodam as threads de render, gravação e submit (`VICTORY_FAST_CORES`), e 4 E-cores (vs 12). O DirectStorage cria workers conforme o total de núcleos lógicos (20 workers no i7-12700KF). |
| **Placa de Vídeo (GPU)** | **NVIDIA GeForce RTX 4070 12GB**                                                                                            | **NVIDIA GeForce RTX 4070 12GB**                                                                    | **Correspondência 1:1 exata.** Mesma arquitetura Ada Lovelace, mesmo limite de waves de 32 lanes (`min=32 max=32`), mesmo suporte a Mesh Shaders, SM 6.6 e GPU Upload Heaps (Resizable BAR), e mesmo orçamento de VRAM (~10.2 a 11.2 GB).                                                                                           |
| **Memória RAM**          | **32 GB**                                                                                                                   | **32 GB**                                                                                           | **Correspondência 1:1 exata.** O processo consome ~22.9–24 GB de commit privado (~16–18.5 GB em RAM física) mais ~3.8–5.7 GB de memória compartilhada com a GPU, deixando 0.85–3.6 GB livres. Exige Pagefile configurado no SSD.                                                                                                    |
| **Armazenamento**        | **SSD 1 TB**                                                                                                                | SSD NVMe                                                                                            | Essencial para streaming via DirectStorage (`XCRDAPI.dll`), leitura da biblioteca mapeada de pipelines (`~310 MB`), cache de shaders traduzidos e arquivo de paginação do Windows.                                                                                                                                                  |

---

## 4. Estrutura Completa do Repositório e Arquitetura de Crates

```text
TTA-TonyTheftAuto/
├── .cargo/config.toml           # Alias `cargo xtask`
├── .githooks/pre-commit         # Hook que executa `cargo xtask policy --staged`
├── .github/workflows/ci.yml     # Pipeline CI (clippy default, clippy --all-features, cargo test)
├── AGY.md                       # Diretrizes comportamentais e de engenharia para agentes de IA
├── Cargo.toml                   # Manifesto do workspace Rust (resolver 3, edition 2024, perfil `diag`)
├── rust-toolchain.toml          # Toolchain pinado: 1.98.1 (x86_64-pc-windows-msvc, rustfmt, clippy)
├── victory.example.toml         # Exemplo de configuração de caminhos (game_dir, cache_dir, data_dir)
├── apps/
│   └── victory/                 # CLI principal (`inspect`, `census`, `lib-exports`, `shader-info`, `translate`, `run`, `config`)
├── crates/
│   ├── victory-core/            # Configuração (`Config`), validação `ensure_outside_repo`, logging (`tracing`)
│   ├── victory-pe/              # Parser read-only de imagens PE32+ (x86-64), seções, imports, TLS e `.lib`
│   ├── victory-loader/          # Patching de PE para DLL, mapeamento, TLS slot 0 redirect, crash handler, emulação Zen 2 (`console_insn.rs`)
│   ├── victory-hle/             # Implementação das APIs do console Xbox Series (`xmem`, `dstorage`, `d3d12x`, `xgameruntime`, `gameinput`, `audio`, `files`, etc.)
│   ├── victory-gpu/             # Backend D3D12.X -> D3D12 Host, gerenciamento de memória/views/guards, command lists/queues, indirect draws, pipelines, frame shot
│   ├── victory-shader/          # Recompilador de shaders AMD GFX10 -> DXIL SM 6.6, structurizer, resource tracker, emulador BVH ray intersection, otimizador bitcode
│   ├── victory-formats/         # Layouts de texturas tiled do console (detiling/tiling), decodificador BCPack e áudio XMA2
│   ├── victory-pipeline/        # Trait `Converter` e cache endereçado por conteúdo (BLAKE3)
│   └── victory-game/            # Formatos específicos do título (`sgd5.rs` para containers de shaders compactados) e identificação de builds
├── diagnostics/
│   ├── README.md                # Documentação dos logs de diagnóstico higienizados
│   └── timing-run-2026-11-25.txt# Log real de execução (Run 278) com métricas detalhadas de CPU, GPU e memória
├── docs/
│   ├── architecture.md          # Diagrama de fluxo de dados, resolução de imports e pipeline de shaders
│   ├── asset-policy.md          # Regra #1 de proteção contra commit de dados proprietários
│   └── fork-ray-tracing.md      # Arquitetura do ray tracing do título (`XboxBvhBuilder.dll` + instructions BVH)
├── tests/
│   └── fixtures/hle-probe/      # DLL sintética ("stand-in title") usada pelos testes de integração do loader
└── xtask/                       # Ferramenta de manutenção (`cargo xtask policy`, `cargo xtask install-hooks`)
```

---

## 5. Fase Atual do Projeto (Status Detalhado — Run 279)

### 5.1. O que já está funcional:

- **Boot, Menus e Tela Inicial:** Funcionam a **30 FPS** constantes (taxa nativa do console), com áudio de menu, vídeo de abertura (`bink2scarlett.dll`), decodificação de vozes XMA e streams Opus, e entrada via controle XInput ou teclado mapeado.
- **Sistema de Save/Load:** O jogo salva checkpoints automaticamente em `VICTORY_DATA_DIR` e os recarrega corretamente.
- **Cutscene de Abertura:** Reproduz do início ao fim, na ordem correta e iluminada (cartões de título, créditos, cenas noturnas e ao entardecer).
- **Cena Inicial de Gameplay (Prólogo) e Mundo Aberto Inicial:**
    - Renderiza personagens, paredes, texturas, céu, exterior iluminado pelo sol, HUD e menu de pausa.
    - **Física e Renderização da Água (Corrigida nos Runs 276–279):** Com a integração do PR #999 (`VICTORY_TEXTURE_BACK=1` em `crates/victory-gpu/src/texback.rs`) e `VICTORY_CARD_HASH_LEN=1`, as texturas de altura e deslocamento das ondas geradas por compute shaders são lidas de volta e convertidas para o layout tiled na memória do título, permitindo que a CPU calcule a flutuação dos barcos (resolvendo o bug em que o barco afundava e a missão falhava imediatamente).

### 5.2. Métricas Atuais de Desempenho:

- **Primeiras salas (câmera parada):** **8 a 10.3 FPS** (~97 a 109.7 ms por frame em ~3.850 draws; ~122 ms em vistas mais pesadas com 6.774 draws).
- **Cutscene de abertura:** **5 a 8.5 FPS** dependendo do trecho.
- **Câmera em movimento / Streaming de mundo:** Média cai para **~4.5 FPS**, com cerca de metade do tempo gasto em frames longos de **~490 ms** nos quais a GPU fica ociosa por ~330 ms aguardando jobs da CPU do título (principalmente ~850 remapeamentos de memória via `CopyPageMappingsBatchX`, ~260 uploads de textura e ~450 leituras de disco em um único frame).

### 5.3. Conjunto de Switches do Run 279 (Melhor Configuração Testada até Agora):

As otimizações mais recentes estão protegidas por variáveis de ambiente (desligadas por padrão). O conjunto que entregou o melhor resultado visual e de desempenho no Run 279 é:

```powershell
$env:VICTORY_LEVELS_ON_DEMAND="1"
$env:VICTORY_ASYNC_SUBMIT="1"
$env:VICTORY_QUEUE2="1"
$env:VICTORY_INDIRECT_WINDOW="1"
$env:VICTORY_TEXTURE_NO_WAIT="1"
$env:VICTORY_MERGE_GAP="64"
$env:VICTORY_MERGE_RUNS="4096"
$env:VICTORY_STAGING_POOL="0"
$env:VICTORY_COPY_PLAIN="1"
$env:VICTORY_JOIN_PARTS="1"
$env:VICTORY_BACK_OWN_VIEW="1"
$env:VICTORY_INDIRECT_GATHER="1"
$env:VICTORY_CARD_REHASH_RUNS="1"
$env:VICTORY_CARD_WINDOWS_MB="2048"
$env:VICTORY_CARD_BUFFERS_MIN_KB="64"
$env:VICTORY_CARD_BUFFERS_MB="1280"
$env:VICTORY_TEXTURE_BACK="1"
$env:VICTORY_CARD_HASH_LEN="1"
$env:VICTORY_ABSENT_ONCE="1"
```

---

## 6. Problemas Conhecidos e Gargalos Técnicos para Concluir o Projeto

Para atingir o objetivo final do projeto (**mundo renderizado corretamente, com iluminação completa e taxa de quadros jogável rumo aos 30 FPS / 33.3 ms no PC alvo, sem perda de dispositivo**), existem **5 frentes técnicas principais** identificadas nos logs e no código:

### 6.1. Iluminação Indireta e Sombras (Ray Tracing em `docs/fork-ray-tracing.md`)

- **Sintoma anterior:** Tudo que não recebe luz direta do sol ficava completamente preto (interiores sem sol, lado sombreado de rostos/personagens, salas iluminadas apenas por lâmpadas).
- **Implementado em código e validado offline na RTX 4070 (`wave32` + `dxil.dll`) na Fase 5 (`plans/documentacao/ray-tracing-e-iluminacao.md`):**
    1. **52 de 52 programas do `XboxBvhBuilder.dll` traduzidos, validados no `dxil.dll` e com pipelines criados na RTX 4070 (`wave32`):** análise de uniformidade por console-wave em ponto fixo (`lane_uniform` + `branch_regions` em `victory-shader/src/emit/uniform.rs`, reconhecendo `ThreadIdInGroup(0) >> log2(wave)`, `ds_read*` em endereço uniforme, predicados `v_cmp*`/`v_cmpx*` e loops wave-uniformes com proteção contra circularidade), satisfazendo a trava *all-or-none* de `VICTORY_BVH_BUILDER=1` com zero barreiras de grupo dentro dos loops por wave.
    2. **64 de 64 programas `image_bvh*` (incluindo os 5 de shadow-mask) traduzidos, validados no `dxil.dll` e com pipelines criados na RTX 4070 (`wave32`):** adicionado o root SRV `SLOT_VIEW_ADDRESSES = 252` (`HostHeap::view_addresses` + `view_title_address` suportando buffer views e `RAYTRACING_ACCELERATION_STRUCTURE`) para descritores dinâmicos de `RootType::ResourceHeap` lidos apenas pelo endereço raw de 40 bits, e estendido `mask_dword()` + `widen()` para `MASK_ELSEWHERE` em compute nativo `wave32` (zero barreiras).
    3. **Pré-mapeamento limitado, modo GPU-only BVH padrão, rehash pós-quarentena de `card.before`, reciclagem de janelas (`CopySlotPool`) e orçamento VRAM `1280/256 MB` (`victory-gpu/src/{memory.rs, shadow.rs, inplace.rs, pipeline.rs, draw.rs, list.rs, host.rs}`, `victory-shader/src/{structure.rs, emit/lower.rs}`, `victory-hle/src/modules/xmem.rs`):** Rodada 7 validou ao vivo **17 minutos completos com 0 crashes** em modo GPU-only BVH (`DEFAULT_RAW_WRITEBACK = false`) e GPU **-70%** (`57–90 ms`); Rodada 8 confirmou melhora de frame time para ~`250 ms` (~`4,5 FPS`, 0 crashes) com `merge_piece` SIMD e `1,5 GB` de VRAM livre, isolando 3 causas-raiz corrigidas na Rodada 9: (a) **rehash GPU pós-quarentena de `card.before` + corte de lista (`maybe_cut_for_quarantine`) e particionamento de submissões mistas (`partition_quarantine_batches`)**, eliminando o vazamento de `+800–1.100` peças/frame (`1.649–2.428` vs `962–1.336` na Fase 4) de escritas BVH sobre buffers `card.is_some()` (causa real dos artefatos esticados e cabeças invisíveis); (b) **reciclagem de janelas não mapeadas via `CopySlotPool` + `reclaim_unmapped()` + `null_raw_uav_at()`, `Root::View` exclusivo do builder (`should_premap_root_views`) e `DEFAULT_MAX_COPIES = 896`**, eliminando o pinning permanente de `1.738` janelas soltas (`7.076 MB`) que causava 99% de RAM e até 10 GB de swap; (c) ajuste nos launchers locais para `VICTORY_CARD_WINDOWS_MB=256` + `VICTORY_CARD_BUFFERS_MB=1280` (atacando a regressão de GPU `156–168 ms` preservando `~1,25 GB` livres em VRAM).
    4. `[INCERTEZA]` Validação ao vivo da Rodada 9 no Modo Completo GPU-only BVH (fim dos artefatos esticados e cabeças invisíveis, queda de RAM/swap e melhora do tempo de GPU com `1280/256 MB`) pendente de execução pelo usuário.

### 6.2. Gargalo da Thread de Submissão e Copy-Back Desnecessário (`victory-gpu`)

- **Consultas `VirtualQuery` em blocos não mapeados (`VICTORY_ABSENT_ONCE`) — Verificado ao vivo na Fase 2:** migrado para invalidação orientada a eventos (`ABSENT_EVENT_ONLY`, `title_memory_committed` conectado ao `XMemVirtualAlloc`, nota inicial em `protect_here`). Em 5 sessões reais (~35+ min totais): **0** perguntas redundantes ao Windows contra **98,6M+** acertos no cache (**100,00% de hit rate**, 0 artefatos).
- **Afinidade híbrida e DirectStorage para Intel i7-12700KF (8P/16T + 4E) — Verificado ao vivo na Fase 2:** piso `VICTORY_SLOW_CORES_MIN=4` e 4 workers DirectStorage nos 4 E-cores (`ok=true`), com **0,00%** de vazamento para E-cores em todas as sessões.
- **Copy-Back Seletivo por Página de 64 KiB (`VICTORY_SELECTIVE_BACK=1|alt`) — Opt-in / Experimental (`plans/documentacao/otimizacao-submit-thread-e-copyback.md`):** implementado com `SelectivePageMap`, `skip_guard`, rastreamento de escritas reais (`real_written`, `g.opened`, `writing_own_fallback`, `on_copy_stale`) e rebuild atômico de `TRACKED`. Em testes ao vivo (5 sessões), alcançou **420 promoções** (reduzindo falsos `stale_w` de 2.317 → 29), mas 411/420 foram rebaixadas por views dinâmicas sobrepostas / leituras em transição de cena (gerando um leve artefato transitório sem flush síncrono VRAM→RAM), e `VICTORY_BACK_READS=1` revelou que **~49% (~24,5 MB/frame)** do copy-back vive em heaps privados `MEM_WRITE_WATCH` (`own == false`, liderados por um buffer privado de 90 MiB que sofre ping-pong de re-upload de ~31,5 MB/frame via `GetWriteWatch`). Mantido desligado por padrão (opt-in) e documentado para evolução futura.
- **Overhead das listas `send-and-hash` e `compare` na GPU:** Medido em **23,5–29 ms** (`send-and-hash`) e **6,2–7,5 ms** (`compare`) no PC alvo (alvo da Fase 4).

### 6.3. Travamentos (Stutters de ~420–490 ms) durante Movimentação de Câmera e Streaming

- **Resolvido e verificado ao vivo na Fase 3 (`plans/documentacao/otimizacao-streaming-xmem.md`):**
    - **Rastreamento $O(1)$ de aliases compartilhados (`xmem.rs`, `inplace.rs`, `watch.rs`, `backreads.rs`):** `Physical::shown` e `Views::pages` migrados de `Vec<usize>` para `HashSet<usize>` (eliminando varreduras `Vec::retain` sobre 54.855+ endereços da página nula) e `pages_of_bounded()` evitando clones de ~438 KiB antes da checagem `MANY_VIEWS`.
    - **Views persistentes por seção + bitmap de commit (`xmem.rs`):** `Section::persistent` (escape hatch `VICTORY_XMEM_PERSISTENT_VIEW=0`) e `committed: Vec<AtomicU64>` em `write_physical` / `page_window` eliminam milhares de `MapViewOfFile`/`UnmapViewOfFile` (TLB shootdowns em 20 threads) por frame de streaming DirectStorage, com coerência `SEC_RESERVE` cross-view verificada em testes no Windows 11.
    - **Lote em `CopyPageMappingsBatchX` (`queue.rs`, `resource.rs`, `d3d12x.rs`, `xmem.rs`):** `map_alias_batch` executa em chunks de 64 páginas por lock com unmap→map imediato por página (~20 µs de janela) + caminho rápido `exact_single` no modo padrão 1 pág/view, e notificação `title_memory_remapped` estritamente pós-`MapViewOfFile3`. O teste A/B de `VICTORY_REMAP_COALESCE=alt` confirmou que coalescência multi-página é mais lenta (`298,8` vs `269,2 ms`), gera 63 fallbacks `os error 487` e eleva faults `plaincopy` em +22% (causa do antigo bug de rostos do upstream), permanecendo desligada por padrão.
    - **Orçamento cumulativo de upload de texturas (`draw.rs`):** acumulador `SPENT_US` por frame + suavização opt-in `VICTORY_TEXTURE_SMOOTH_MS=<ms>` (`texture_stage_budget`) preservando sempre o catchup `3×` de backlogs (`due_len >= 1024`) para carregamento rápido de ambientes e personagens.
    - **Resultados ao vivo (3 sessões, ~26 min, 0 crashes/device losses):** frames longos em mundo 3D reduzidos de **407,8–472,8 ms** para **269,2–317,8 ms (-22% a -43%)**, aquisições de lock `remapping` em **-83% a -85%** (`662–773 -> 112,4`/frame, espera máx. `3,8 ms`) e frames usuais melhorados para **94,7–103,1 ms** (`submit 77,3–82,6 ms`). Na Rodada 3, `VICTORY_PAGE_WRITES=1` reenviou `15.098` slots atualizados pelo DirectStorage (`tex=7,0 ms`, `145.623` texturas enviadas) e **eliminou os rostos pretos** (`[INCERTEZA: pontos coloridos pontuais permaneceram em 2 rostos isolados sob alta rotatividade de VRAM]`).

### 6.4. Otimização de Shaders, Indirect Draws e Pipelines Faltantes

- **Implementado em código e validado em suíte de testes/WARP na Fase 4 (`plans/documentacao/otimizacao-gpu-shaders-e-indirect.md`):**
    - **Correção do Passe `WIDE` (`VICTORY_SHADER_OPT=127`, bit 64 em `victory-shader/src/emit/{bitcode/opt.rs, shader.rs, mod.rs}`):** `Module::trim_wide_raw_loads()` + `wide_raw_load_trim()` executam logo após `drop_dead()` e encolhem chamadas `dx.op.rawBufferLoad.*` raw (`opcode 139`, `elementOffset = undef`) para a menor máscara DXIL contígua viva (`1`, `3`, `7` ou `15`), deslocando endereço (`+4*lo`) e índices `Extract` quando há dwords mortas iniciais. No padrão do Run 277 (`s_buffer_load_dwordx4` em offset `328` de view de `340` bytes com 4ª dword morta), o load encolhe de `mask=15` para `mask=7` (validado em `dxil.dll` + WARP). `DEFAULT` permanece `63` até confirmação visual da água na RTX 4070 (`[INCERTEZA]`).
    - **`CARD_COMPARE_WIDE` 64 threads/bloco + `sync list` em lote (`victory-gpu/src/host.rs`, `VICTORY_CARD_HASH_WIDE=1` padrão, `0` legado):** substitui 1 thread/bloco (`4.096` loads seriais) por 64 threads/bloco (`64` loads coalescidos de 1 KiB + redução `groupshared` não-comutativa) e agrupa todas as cópias → 1 `ResourceBarrier` combinada → dispatches paralelos de hash (atacando os `20,4 ms` de `send-and-hash` + `6,1 ms` de `compare` medidos na RTX 4070).
    - **Expansão Multi-Segmento de `VICTORY_INDIRECT_GATHER` (`draw.rs`, `list.rs`, `host.rs`, `VICTORY_INDIRECT_GATHER_SPLIT=1` padrão) & Telemetria Compute `> 65.535` (`indirect.rs`, `host.rs`):** elimina falsos `gather_close()` em dispatches/draws descartados (`107–400`/frame do BVH builder) ou read-only, e adiciona corte preguiçoso de segmento (`maybe_cut_for_gather`, `should_cut_for_gather`, `MAX_GATHER_CUTS = 8`) para rajadas de draws indiretos dispersos após dispatches com escrita (`118–338`/frame antes rejeitados). Restaura telemetria GPU-side em `budget[3..=4]` para dispatches indiretos de compute `> 65.535` em X (`compute_dispatch_x_chunks`), mantendo o limite legal D3D12 sem remodelagem inválida em Y.
    - **Análise Empírica dos Slots `0x1c8` e `0x218` (`device.rs`, `root.rs`):** confirmado que `description[0]` é o objeto `RootSignature` (`root::blob_len_if_root`), seguido de blobs pré-compilados de estado de hardware + ISA GFX10 bruto (não DXIL), e que retornar `E_NOTIMPL` com `*out = null` aciona o fallback DXIL padrão do título com **0 draws/frame descartados por pipeline nulo** em mundo 3D (`[INCERTEZA]` sobre campos internos privados dos sub-blobs de hardware).
    - **Resultados ao vivo na RTX 4070 12 GB (`live-run-phase4.log`, 0 erros/panics/device losses):** `send-and-hash` caiu **-74,5%** (`18,82 -> 4,80 ms`; cenas pesadas `22,12 -> 6,16 ms`), `compare` caiu **-65,5%** (`5,31 -> 1,83 ms`), GPU total caiu **-35,5% a -36,4%** (`53,0 -> 34,2 ms` normal; `68,7 -> 43,7 ms` em >3.500 draws, com o tempo de GPU do jogo caindo `-5,0 ms` de `40,5 -> 35,5 ms`), frames longos 3D (sem compilação inicial) caíram **-21,3%** (`314,0 -> 247,0 ms`) e janelas pós-aquecimento atingiram **74–86 ms (11,6–13,5 FPS)**. A GPU agora fica ociosa por **51,1–73,2 ms/frame**, provando que o gargalo de FPS remanescente é 100% CPU `submit thread`. O gather cresceu **+182%** (`504 -> 1.420`/frame; `stopped` caiu **-73,6%**), `root_sig_bytes` foi confirmado em runtime (`1304`/`1328`/`112`) e a telemetria compute registrou `0,33–1,67`/frame pedindo `86.800–96.864` grupos em X. Iluminação interna do prólogo melhorou sem regressão de `WIDE`; personagens pretos na sombra permanecem alvo da Fase 5 (Ray Tracing).

### 6.5. Estabilidade e Prevenção de `DXGI_ERROR_DEVICE_REMOVED`

- Ocorreram duas perdas de dispositivo nos testes longos recentes: Run 276 (após 6 min com `VICTORY_TEXTURE_BACK=1`) e Run 277 (após 49 min, 8 ms após o `sweep` liberar 150 cópias de textura enquanto o orçamento de VRAM de 10.2 GB estava próximo do limite).
- **Resolvido em código e validado em suíte de testes na Fase 1 (`plans/documentacao/estabilidade-vram-e-retire.md`):**
    - `host::retire`/`bury` sincronizado com watermarks da direct queue e de ambas as lanes da copy queue (`queue2.rs`, via `can_bury()`); `sweep()` drena `bury()` antes de checar refcounts; `tiles::give_back()` e `shadow::exact()` aposentam heaps/shadows via `retire()`.
    - `HostHeap::kept` (`descriptor/host.rs`) retém `KeptResource` com `Arc<HostTexture>` (protegendo `Tiled` heaps contra drop prematuro); `HostList::keep_texture` protege barreiras UAV, `OMSetRenderTargets` e `Host::present_now()`; `host_barrier` bloqueia aliasing barriers ilegais sobre recursos _committed_ do host (`E_INVALIDARG` no `Close()`); lookups TOCTOU via `host_resource()` removidos do código de produção.
    - `texback::record` e `resource::texture_kind` endurecidos (`validate_footprints`, exclusão de depth-stencil/MSAA/não-2D); `resource::let_go_idle` e `shadow::let_go_idle` endurecidos para contabilidade de VRAM em 12 GB.
    - `[INCERTEZA]` A confirmação final de ausência total de `device removed` em sessões reais de 6 a 49 minutos (Runs 276/277) e o ajuste fino de orçamento VRAM em mundo aberto permanecem pendentes até a disponibilidade do dump do jogo.

---

## 7. Diagnóstico do Ambiente Local e Baseline da Suíte de Testes (Verificado em 2026-11-25)

Durante a inspeção e configuração técnica do ambiente local nesta máquina (**Intel i7-12700KF | RTX 4070 12GB | 32GB RAM | SSD 1TB**):

- **Git & Repositório:** Clone ativo na branch `main` (commit `d827419`), apontando para `https://github.com/Vapg2015/TTA-TonyTheftAuto.git`. Hooks instalados via `cargo xtask install-hooks` (`.githooks/pre-commit`).
- **Rust Toolchain (`rustup`):** O toolchain pinado em `rust-toolchain.toml` (`1.98.1-x86_64-pc-windows-msvc` com `rustfmt` e `clippy`) está instalado e ativo (`rustc 1.98.1`, `cargo 1.98.1`).
- **MSVC & Windows 10/11 SDK (`Visual Studio 2022 BuildTools`):** Instalado em `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools` com `Microsoft.VisualStudio.Workload.VCTools` (`link.exe`, bibliotecas de importação do Windows e `C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxil.dll`).
- **Dados do Jogo (`victory.toml`):** Configurado localmente em `victory.toml` (git-ignored, apontando para o dump do título fora do repositório, validado por `victory config` e `cargo xtask policy` conforme Regra #1).
- **Estrutura da Suíte de Testes Raiz (`/tests`):** Integrada ao workspace Cargo como pacote `victory-tests` (`tests/Cargo.toml`, `tests/suite.rs`, `tests/phase0_baseline.rs`, `tests/phase1_gpu_stability.rs`, `tests/phase2_submit_and_threads.rs`, `tests/phase3_streaming_and_xmem.rs`, `tests/phase4_gpu_opt.rs`, `tests/phase5_ray_tracing.rs`), mantendo `tests/fixtures/hle-probe` excluído como fixture standalone. Toda nova funcionalidade deve registrar testes em `/tests` para execução automática via `cargo test --workspace --locked`.
- **Estado da Fase 0 (Baseline, Clippy e Política de Assets — Concluída em 2026-11-25):**
    - Corrigida a violação de tamanho em `diagnostics/timing-run-2026-11-25.txt` (recortado para `373.481 bytes`, abaixo do limite de `524.288 bytes` de `xtask/src/policy.rs`, preservando o cabeçalho de inicialização e as últimas 1.200 linhas de métricas de mundo).
    - Corrigida a condição de corrida entre os 2 thread groups de 64 lanes no teste `indirect::tests::warp_budget_saturates_without_wraparound_and_preserves_draw_fields` (`crates/victory-gpu/src/indirect.rs`), aceitando `[1, 2]` (Grupo 0 vencedor) ou `[64, 65]` (Grupo 1 vencedor).
    - Corrigidos todos os 11 avisos pré-existentes do Clippy em `crates/victory-gpu` (`resource.rs`, `fpsbox.rs`, `draw.rs`, `pipeline/library.rs`, `queue.rs`, `shadow.rs`, `watch.rs`, `indirect.rs`) tanto no perfil padrão quanto em `--all-features`.
    - Documentação dedicada registrada em `plans/documentacao/fase0-baseline-e-suite-de-testes.md`.
- **Estado da Fase 1 (Estabilidade GPU, Lifetimes e Gestão de VRAM 12 GB — Concluída em código/testes em 2026-11-25):**
    - Corrigidas 8 causas-raiz de UAF, TOCTOU, descarte prematuro de `Tiled`/`ID3D12Heap`/shadows, validação de `texback` e aliasing barriers ilegais em recursos _committed_ em `crates/victory-gpu`.
    - Eliminado o crash intermitente `0xc0000005` no teardown paralelo de `queue2::tests::Warp` (`5/5` execuções paralelas consecutivas de `victory-gpu --lib` sem falhas).
    - Adicionados 12 novos testes (7 unitários em `victory-gpu` + 5 de integração em `tests/phase1_gpu_stability.rs`), elevando a suíte do workspace para **602 passed, 0 failed, 12 ignored**.
    - Documentação dedicada registrada em `plans/documentacao/estabilidade-vram-e-retire.md`. `[INCERTEZA: confirmação empírica de sessão longa no título real pendente de execução em gameplay.]`
- **Estado da Fase 2 (Thread de Submissão, Copy-Back Seletivo 64 KiB e Afinidade i7-12700KF — Concluída e verificada ao vivo em 2026-11-26):**
    - `VICTORY_ABSENT_ONCE=1|event` validado ao vivo em 5 sessões com **100,00% de hit rate** (`0` perguntas redundantes vs `98,6M+` hits acumulados).
    - Piso `VICTORY_SLOW_CORES_MIN=4` e pool DirectStorage 1:1 (`4` workers nos 4 E-cores do i7-12700KF) validados ao vivo com **0,00%** de vazamento para E-cores em todas as sessões.
    - `VICTORY_SELECTIVE_BACK=1|alt` evoluído para granularidade de 64 KiB com rastreamento de escritas reais (`real_written`, `g.opened`, `writing_own_fallback`, `on_copy_stale`) e mantido **opt-in / experimental (desligado por padrão)** após 5 sessões ao vivo comprovarem 420 promoções mas 411 rebaixamentos `layer` (leve artefato transitório em transição de cena por views dinâmicas sobrepostas sem flush síncrono) e revelarem que ~49% do copy-back vive em heaps privados `MEM_WRITE_WATCH` (oportunidade futura via section-backed memory).
    - As 5 sessões reais (~35+ min totais) também confirmaram a estabilidade da Fase 1 (**0 erros / 0 panics / 0 `device removed`**; VRAM estável em 9.708 / 10.873 MB) e coletaram o baseline real do PC alvo (mundo 3D: **121–128 ms / ~8 FPS** a 4.800–7.500 draws, submit **96–101 ms**, GPU ociosa **31–41 ms**; 473 frames longos de streaming: `remapping` médio **154,1 ms**, pico **3.377,7 ms**). Nota de hardware: Resizable BAR (`GPU upload heaps`) reportado `supported=false` nesta máquina.
    - Adicionados 16 novos testes na Fase 2 (12 unitários em `victory-gpu`/`victory-hle` + 4 de integração em `tests/phase2_submit_and_threads.rs`), elevando a suíte do workspace para **618 passed, 0 failed, 12 ignored**, com `cargo xtask policy` e `cargo clippy` (padrão e `--all-features`) limpos.
    - Documentação dedicada atualizada em `plans/documentacao/otimizacao-submit-thread-e-copyback.md`.
- **Estado da Fase 3 (Eliminação de Stutters de Streaming em `xmem`, Views Persistentes e Orçamento de Texturas — Concluída e verificada ao vivo em 2026-11-26):**
    - Implementados rastreamento $O(1)$ com `HashSet` (`Physical::shown`, `Views::pages`, `pages_of_bounded`), views persistentes por seção `SEC_RESERVE` com bitmap de commit em `write_physical`/`page_window` (`VICTORY_XMEM_PERSISTENT_VIEW=0` para desativar), `CopyPageMappingsBatchX` em lote (`xmem::map_alias_batch` com chunks de 64 páginas, unmap→map imediato por página + `exact_single`, notificação pós-`MapViewOfFile3` e `VICTORY_REMAP_COALESCE=1|alt` experimental desligado por padrão), e orçamento cumulativo/suavização de `heap_textures` preservando sempre o catchup `3×` de backlogs (`due_len >= 1024`).
    - Validado em 3 sessões reais (~26 min, 0 crashes/device losses): frames longos em mundo 3D caíram de **407,8–472,8 ms** para **269,2–317,8 ms (-22% a -43%)**, locks `remapping` caíram **-83% a -85%** (`662–773 -> 112,4`/frame, espera máx. `3,8 ms`) e frames usuais melhoraram de **117,8–125,2 ms** para **94,7–103,1 ms** (`submit 77,3–82,6 ms`). Com `VICTORY_PAGE_WRITES=1` na Rodada 3 (`15.098` slots reenviados a 0 VRAM extra), os rostos totalmente pretos desapareceram (restando pontos coloridos em apenas 2 rostos isolados).
    - Adicionados 6 novos testes (4 unitários em `victory-hle`/`victory-gpu` + 2 de integração em `tests/phase3_streaming_and_xmem.rs`), elevando a suíte do workspace para **624 passed, 0 failed, 12 ignored**, com `cargo xtask policy` e `cargo clippy` (padrão e `--all-features`) limpos.
    - Documentação dedicada atualizada em `plans/documentacao/otimizacao-streaming-xmem.md`.
- **Estado da Fase 4 (Otimização de Tempo de GPU: `WIDE`, `CARD_COMPARE_WIDE`, `VICTORY_INDIRECT_GATHER` Multi-Segmento e Slots `0x1c8`/`0x218` — Concluída e verificada ao vivo em 2026-11-26):**
    - Implementado `Module::trim_wide_raw_loads` + `wide_raw_load_trim` (`victory-shader`, ativado via `VICTORY_SHADER_OPT=127` com `opt::WIDE` repassado em `shader.rs`), `CARD_COMPARE_WIDE` 64-threads/bloco + loteamento da `sync list` (`VICTORY_CARD_HASH_WIDE=1` padrão), `VICTORY_INDIRECT_GATHER_SPLIT=1` + correção de falsos `gather_close()` + telemetria GPU-side de dispatches compute `> 65.535` em X (`budget[3..=4]`, `compute_dispatch_x_chunks`), e instrumentação/diagnóstico seguro dos slots `0x1c8`/`0x218` (`root::blob_len_if_root`, `device::unknown_pipeline_calls`).
    - Validado ao vivo na RTX 4070 12 GB (0 erros/panics/device losses): GPU total caiu **-35,5% a -36,4%** (`53,0 -> 34,2 ms` normal; `68,7 -> 43,7 ms` pesado), `send-and-hash` **-74,5%** (`18,82 -> 4,80 ms`), `compare` **-65,5%** (`5,31 -> 1,83 ms`), `Gathered` **+182%** (`504 -> 1.420`/frame, `Stopped` **-73,6%**), frames longos 3D **-21,3%** (`314,0 -> 247,0 ms`) e janelas pós-aquecimento em **74–86 ms (11,6–13,5 FPS)**, com GPU ociosa `51,1–73,2 ms` (teto de FPS agora 100% CPU `submit thread`).
    - Adicionados 11 novos testes (3 em `victory-shader`, 3 em `victory-gpu` e 5 em `tests/phase4_gpu_opt.rs`), elevando a suíte do workspace para **635 passed, 0 failed, 12 ignored**, com `cargo xtask policy` e `cargo clippy` (padrão e `--all-features`) limpos.
    - Documentação dedicada atualizada em `plans/documentacao/otimizacao-gpu-shaders-e-indirect.md`.
- **Estado da Fase 5 (Iluminação Completa em Áreas Sombreadas — Ray Tracing End-to-End em `wave32` — Implementada e validada offline/testes em 2026-11-26):**
    - `lane_uniform()` + `branch_regions()` em ponto fixo (`victory-shader/src/emit/uniform.rs`) desbloquearam os 3 scans faltantes: **52/52** shaders do `XboxBvhBuilder.dll` traduzidos, validados no `dxil.dll` e com pipelines criados na RTX 4070 (`wave32`).
    - `SLOT_VIEW_ADDRESSES = 252` (`HostHeap::view_addresses`, `view_title_address`, `Lower::view_address` para `RootType::ResourceHeap`) + suporte nativo `wave32` a `MASK_ELSEWHERE` com `widen()` desbloquearam todos os **5/5** shaders de shadow-mask ray traversal (**64/64** `image_bvh*` = 100%, validados no `dxil.dll` e com pipelines criados na RTX 4070).
    - **Validado ao vivo nas Rodadas 3–8 e corrigido na Rodada 9:** Rodada 7 confirmou **17 minutos completos com 0 crashes** em modo GPU-only BVH (`DEFAULT_RAW_WRITEBACK = false`) e GPU **-70%** (`57–90 ms`); Rodada 8 melhorou o frame time para ~`250 ms` (~`4,5 FPS`, 0 crashes) com `merge_piece` SIMD e `1,5 GB` de VRAM livre. A Rodada 9 corrige as 3 causas-raiz isoladas no log da Rodada 8: rehash GPU pós-quarentena de `card.before` + corte de lista (`maybe_cut_for_quarantine`) e particionamento de submissões mistas (`partition_quarantine_batches`) contra vazamento de `+800–1.100` peças/frame (artefatos esticados e cabeças invisíveis), reciclagem de janelas não mapeadas via `CopySlotPool` + `reclaim_unmapped()` + `Root::View` exclusivo do builder + `DEFAULT_MAX_COPIES = 896` contra RAM 99%/10 GB swap, e `VICTORY_CARD_WINDOWS_MB=256` + `VICTORY_CARD_BUFFERS_MB=1280` nos launchers locais contra GPU `156–168 ms`.
    - Adicionados 24 novos testes na Fase 5 (7 em `victory-shader` incluindo 4 executados no hardware RTX 4070, 10 em `victory-gpu` e 7 em `tests/phase5_ray_tracing.rs`; suíte do workspace: **659 passed, 0 failed, 12 ignored**) e documentação dedicada em `plans/documentacao/ray-tracing-e-iluminacao.md`. `[INCERTEZA: validação ao vivo da Rodada 9 no Modo Completo GPU-only BVH pendente de execução pelo usuário.]` Próxima etapa: **Fase 6 (Consolidação de Switches Padrão, Limpeza de Código e Fechamento)** após validação ao vivo.

---

## 8. Diretrizes de Desenvolvimento e Qualidade deste Repositório

Todas as intervenções neste projeto seguem obrigatoriamente:

1. **Regras de `AGY.md`:** Pensar antes de codificar, simplicidade acima de tudo, mudanças cirúrgicas, execução orientada a metas verificáveis, respeito à arquitetura existente, verificação honesta (nunca fingir testes), segurança em primeiro lugar e documentação consistente.
2. **Política de Testes (`/tests` e `cargo test --workspace`):** Toda funcionalidade criada, editada ou implementada deve possuir teste correspondente adicionado à suíte de testes (incluindo `/tests` na raiz do projeto) e passar em `cargo test --workspace --locked` e `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`.
3. **Documentação Contínua:**
    - Atualizar sempre `README.md` e `description.md` a cada funcionalidade criada, editada ou implementada.
    - Criar documentação específica de cada nova funcionalidade em `/plans/documentacao/<funcionalidade>.md`.
4. **Controle de Versão e Asset Policy:** Executar `cargo xtask policy` antes de cada commit e realizar o commit das alterações finalizadas para o GitHub.
5. **Transparência sobre Incertezas:** Nunca inventar comportamentos não confirmados; marcar qualquer ponto que dependa de confirmação empírica ou busca externa com `[INCERTEZA]` e perguntar ao usuário antes de decisões que dependam de sua preferência.

---

## 9. Master Architecture, NVIDIA Ada Suite & Native Launcher Blueprint (Approved 2026-12-12)

> **Master Blueprint:** [`plans/arquitetura-e-modelagem.md`](plans/arquitetura-e-modelagem.md)

### 9.1. Approved Final Targets (`Intel i7-12700KF` + `RTX 4070 12 GB` + `32 GB RAM` + `1 TB NVMe`)

| Dimension | Approved Target & Contract |
| :--- | :--- |
| **Console Profile** | **Xbox Series X** (`ConsoleModel::SeriesX`, default) |
| **Native Base Framerate (FG Off)** | **>= 30 FPS rendered (`<= 33.3 ms/frame`)** with **Full `wave32` Ray Tracing** (`52/52` `XboxBvhBuilder` + `64/64` `image_bvh*`) and **DLSS Quality (`66.7%` internal scale)** |
| **Displayed Framerate (FG On)** | **60 FPS displayed (`<= 16.6 ms`)** via **DLSS 3 Frame Generation 2x (`sl.dlss_g`)** + **NVIDIA Reflex Low Latency Boost (`sl.reflex` + `sl.pcl`)** |
| **Upscaling & Ray Denoising** | **DLSS 3.5 Ray Reconstruction (`sl.dlss_d`)** primary in `RayReconstructionAuto` mode, with `120`-frame hysteretic fallback to **DLSS-SR Transformer (Presets K/J) & DLAA** + `slFreeResources` inactive-weight VRAM eviction |
| **Complete NVIDIA Ada Suite** | `sl.dlss_d`, `sl.dlss` (Transformer K/J + DLAA), `sl.dlss_g` (2x), `sl.reflex` + `sl.pcl`, `sl.nis`, `sl.deepdvc`, `sl.nrd`, HDR10/scRGB swapchain, and D3D12 `GPU_UPLOAD` heaps (Resizable BAR) |
| **Immutable Game Directory** | `<USER_GAME_DIR>` (`G:\`) is **100% read-only**, enforced statically and at runtime via `victory_core::ensure_outside_repo` and `victory_core::ensure_outside_game_dir` |
| **Desktop Launcher & Save Manager** | Lightweight zero-extra-crate native **Win32 + Direct2D 1.1 + DirectWrite + Win11 DWM Dark Mica** GUI (`apps/victory/src/launcher/`, `< 15 MB` RAM, detaches completely on launch) + BLAKE3 transactional save relocation/migration/backup manager (`victory-core::saves`) |
| **Memory & Stability Ceilings** | **VRAM <= 10.2 GB**, **Host RAM <= 28.0 GB**, **0 `DXGI_ERROR_DEVICE_REMOVED`** over 30+ minute gameplay sessions |

### 9.2. Sequential `/feature` Roadmap (`01`..`08`)

1. `01-fix-phase-a-and-immutable-profile`: Fix the 36 `victory-gpu` compile errors from `916b118`, implement `ensure_outside_game_dir` + `VictoryProfile` (`%LOCALAPPDATA%\victory\profile.toml`), and remove any `game_dir` / repo write paths from `host/menu.rs` and `save_share.rs`.
2. `02-cpu-thin-submit-heap-and-alderlake-wait`: Implement `queue/behind.rs` (`ThinSubmitLane`, `VICTORY_THIN=1`), NVIDIA bindless descriptor-heap slot pool & in-place sync, `VICTORY_TEXTURE_POOL`, `VICTORY_WC_NO_BACK`, `VICTORY_SOFT_VIEWS`, and Intel Alder Lake `TPAUSE`/`WaitOnAddress` `monitorx`/`mwaitx` fast-path (`<= 22.0 ms` CPU submit).
3. `03-hle-fidelityfx-and-gbuffer-capture`: Read-only PE inspection + `victory_hle::modules::fidelityfx` (`ffxDispatch` & Series X render-scale hook) + G-Buffer (`NormalRoughness`, `Albedo`, `HitDistance`) and HUD-less color capture with `KeptResource` retention.
4. `04-nvidia-streamline-ada-full-suite`: Signed SDK auto-fetcher (`WinVerifyTrust` + SHA-256 into `%LOCALAPPDATA%\victory\sdk`) and full Streamline Ada integration (`sl.dlss_d`, `sl.dlss`, `sl.dlss_g`, `sl.reflex`/`sl.pcl`, `sl.nis`, `sl.deepdvc`, `sl.nrd`, HDR10/scRGB).
5. `05-raytracing-wave32-bvh-and-rebar-30fps`: ReBAR `512 MB` GPU-Upload windows + `1,280 MB` card buffers, hoisted 64 KiB page-directory lookups in `Lower::memory` for `image_bvh*` loops, Ada SM 8.9 DXIL `bvh64` optimization, `VICTORY_SHADER_OPT=127` (`WIDE`), and live Phase 5 Round 9 verification (`>= 30 FPS` native with Full RT).
6. `06-transactional-saves-and-mnk-input`: Transactional BLAKE3 save relocation/migration/archive manager (`victory-core::saves` + `Z:\` hot-rebind) and complete Mouse & Keyboard (`VICTORY_MNK=1`, external `bindings.ini`).
7. `07-modern-direct2d-desktop-launcher`: Native Win32 + Direct2D 1.1 + DirectWrite + DWM Dark Mica Desktop Launcher (`victory launcher` / default no-arg entrypoint) synchronized 1:1 with in-game F1 Menu & F3 Stats Panel.
8. `08-live-60fps-certification-and-defaults`: 30+ minute hardware certification on `i7-12700KF + RTX 4070 12 GB` (`>= 30 FPS` native / `60 FPS` FG 2x, 0 bytes modified in `<USER_GAME_DIR>`, 0 device losses).

---

## Modules & Features Registry

| Module / Feature | Status | Key Paths | Spec |
| :--- | :--- | :--- | :--- |
| Phase 0 — Baseline, CI & Root Test Suite | `Verified` | `tests/`, `crates/victory-gpu/src/indirect.rs`, `xtask/src/policy.rs` | `plans/documentacao/fase0-baseline-e-suite-de-testes.md` |
| Phase 1 — GPU Lifetime Stability & 12 GB VRAM | `Verified` | `crates/victory-gpu/src/{host.rs,queue2.rs,tiles.rs,shadow.rs,texback.rs}`, `tests/phase1_gpu_stability.rs` | `plans/documentacao/estabilidade-vram-e-retire.md` |
| Phase 2 — Submit Thread, Absent Cache & i7-12700KF Affinity | `Verified` | `crates/victory-gpu/src/{watch.rs,backreads.rs,spread.rs}`, `crates/victory-hle/src/modules/{xmem.rs,dstorage.rs}`, `tests/phase2_submit_and_threads.rs` | `plans/documentacao/otimizacao-submit-thread-e-copyback.md` |
| Phase 3 — Streaming Stutter Elimination (`xmem`) | `Verified` | `crates/victory-hle/src/modules/{xmem.rs,d3d12x.rs}`, `crates/victory-gpu/src/{inplace.rs,resource.rs}`, `tests/phase3_streaming_and_xmem.rs` | `plans/documentacao/otimizacao-streaming-xmem.md` |
| Phase 4 — GPU Shaders & Indirect Gather | `Verified` | `crates/victory-gpu/src/{shadow.rs,indirect.rs}`, `tests/phase4_gpu_opt.rs` | `plans/documentacao/otimizacao-gpu-shaders-e-indirect.md` |
| Phase 5 — End-to-End `wave32` Ray Tracing | `Partially verified` (`[INCERTEZA]` live Round 9) | `crates/victory-shader/src/{emit/uniform.rs,structure.rs}`, `crates/victory-gpu/src/{memory.rs,shadow.rs,descriptor/host.rs}`, `tests/phase5_ray_tracing.rs` | `plans/documentacao/ray-tracing-e-iluminacao.md` |
| Phase A — Streamline & F1/F3 UI Foundation | `Partially verified` (`[INCERTEZA]` live `sl.interposer.dll` ABI in Task `04`; all compile/lifecycle fixes landed in Task `01`) | `crates/victory-gpu/src/{streamline.rs,host/menu.rs,host/panel.rs}` | `plans/documentacao/01-fix-phase-a-and-immutable-profile.md` |
| Task 01 — Immutable Game Dir Policy & `VictoryProfile` | `Verified` | `crates/victory-core/src/{policy.rs,config.rs,profile.rs}`, `crates/victory-gpu/src/{save_share.rs,host/menu.rs}`, `tests/phase6_profile_and_policy.rs` | `plans/documentacao/01-fix-phase-a-and-immutable-profile.md` |
| Task 02 — Thin Submit Lane, Heap Switches & Alder Lake Wait | `Partially verified` (`[INCERTEZA]` live CPU/VEH metrics) | `crates/victory-gpu/src/{queue/behind.rs,descriptor/host.rs,texture.rs,backreads.rs,inplace.rs}`, `crates/victory-loader/src/console_insn.rs`, `tests/phase7_thin_submit_and_wait.rs` | `plans/documentacao/02-cpu-thin-submit-heap-and-alderlake-wait.md` |
| Task 03 — FidelityFX HLE & G-Buffer Capture | `Partially verified` (`[INCERTEZA]` live G-Buffer slots & SL 2.14 tags) | `crates/victory-hle/src/modules/{fidelityfx.rs,mod.rs}`, `crates/victory-gpu/src/{external.rs,streamline.rs,streamline/abi.rs}`, `tests/phase8_nvidia_streamline_and_ffx.rs` | `plans/documentacao/03-hle-fidelityfx-and-gbuffer-capture.md` |
| Task 04 — NVIDIA Streamline Ada Full Suite | `Partially verified` (`[INCERTEZA-3]` live signed SL 2.14.16 RTX 4070 run) | `crates/victory-core/src/sdk.rs`, `crates/victory-gpu/src/{host.rs,streamline.rs,streamline/abi.rs,streamline/suite.rs}`, `tests/phase8_nvidia_streamline_and_ffx.rs` | `plans/documentacao/04-nvidia-streamline-ada-full-suite.md` |
| Master Completion Blueprint (`01`..`08`: Series X >=30/60 FPS, Full RT, Ada Suite & Native Launcher) | `Approved` | `plans/arquitetura-e-modelagem.md`, `apps/victory/`, `crates/victory-{core,loader,hle,gpu,shader}/` | `plans/arquitetura-e-modelagem.md` |

