# Fase 4 — Otimização de Tempo de GPU: Shaders (`WIDE`), `CARD_COMPARE_WIDE` 64-Threads, `VICTORY_INDIRECT_GATHER` Multi-Segmento e Slots de Pipeline `0x1c8`/`0x218`

> **Data:** 2026-11-26  
> **Hardware Alvo:** Intel Core i7-12700KF (8P/16T + 4E/4T) | **NVIDIA GeForce RTX 4070 12 GB** (Ada Lovelace, 46 SMs, waves de 32 lanes) | 32 GB RAM | SSD 1 TB  
> **Escopo:** Fase 4 de `plans/plano-conclusao-projeto.md`

---

## 1. Motivação e Baseline Medido (Rodada 3 da Fase 3 na RTX 4070)

Na validação ao vivo da Fase 3 (mundo 3D na RTX 4070 12 GB), os logs de telemetria (`victory_gpu::framelog`, `victory_gpu::host`, `victory_gpu::draw`) expuseram quatro gargalos/lacunas de GPU bem delimitados:

| Gargalo | Métrica Medida no Mundo 3D (Baseline Fase 3) | Causa Raiz |
|---|---|---|
| **1. `send-and-hash` e `compare` na GPU** | **`20,4 ms`** (`send-and-hash`) + **`6,1 ms`** (`compare`) = **`26,5 ms`/frame** (~50% do tempo total de GPU, superando os `26,3 ms` de todas as 151 listas do jogo!) em `97–336` passes sobre `143–528` blocos de 64 KiB (~1,5 bloco/passe). | `CARD_COMPARE` usava **1 thread por bloco de 64 KiB** (`4.096` leituras seriais não coalescidas por thread; `62/64` lanes ociosas em passes de 1–2 blocos) e a `sync list` intercalava `CopyBufferRegion → ResourceBarrier → Dispatch` serialmente por buffer. |
| **2. Passe `WIDE` (`VICTORY_SHADER_OPT` bit 64)** | Desligado no padrão (`63` vs `127`) apesar de reduzir buffer loads em **38%** (20.154 shaders), por ter escurecido a água no Run 277. | RDNA não possui `s_buffer_load_dwordx3`: um `float3` no offset `328` de uma view de `340` bytes é carregado via `s_buffer_load_dwordx4` (`mask = 15`, bytes `328..344 > 340`). Na versão escalar, `DEAD` apagava o 4º load; com `WIDE`, `DEAD` apagava apenas o `Extract(3)` deixando o `rawBufferLoad(mask=15)` lendo fora da view (hardware discreto zera o vetor inteiro). |
| **3. `VICTORY_INDIRECT_GATHER` interrompido no meio da lista + `Dispatch` indireto > 65.535** | **`118–338` draws indiretos/frame** rejeitados pelo gather — **100% por `"the list had stopped gathering"`** (`GATHER_NONE[1]`), forçando passes inline de clamp + 2 barreiras por draw. Além disso, dispatches indiretos de compute acima de `65.535` grupos em X (`77.000–98.000`, Run 200) estavam sem telemetria desde a migração do `budget` para VRAM. | `draw.rs::dispatch` fechava o gather incondicionalmente mesmo para dispatches descartados (`107–400`/frame do BVH builder desligado) ou read-only; e após um dispatch real com escrita, a command list nunca mais reabria o gather para rajadas subsequentes de draws dispersos. |
| **4. Métodos de criação de pipeline `slot=0x1c8` e `slot=0x218`** | `slot=0x1c8` (`16.384+` chamadas no boot) e `slot=0x218` (`2.048+` chamadas no boot) em `crates/victory-gpu/src/device.rs`. | Necessidade de determinar empiricamente a anatomia dos descritores e confirmar se causam descarte de draws em mundo 3D. |

---

## 2. Alterações Implementadas

### Pilar 1 — Correção do Passe `WIDE` (`crates/victory-shader/src/emit/{bitcode/opt.rs, shader.rs, mod.rs}`)

- **Nova função pura `wide_raw_load_trim(orig_mask: u8, used_mask: u8) -> Option<(u32, u8)>`** (exportada em `victory_shader::emit::wide_raw_load_trim`):
  - Calcula o menor intervalo contíguo de dwords vivos `[lo..=hi]` em bits `0..4`, produzindo `(lo, (1 << (hi - lo + 1)) - 1)` — garantindo sempre uma máscara DXIL legal em `{1, 3, 7, 15}` que nunca acessa dwords mortas antes do primeiro ou depois do último componente vivo.
  - Exemplo direto do Run 277: `orig_mask = 15 (0b1111)`, `used_mask = 0b0111` (4ª dword morta em offset `328` de view de `340` bytes) → `Some((0, 7))` (`rawBufferLoad.f32` com `mask = 7`, bytes `328..340 <= 340`).
  - Dwords iniciais mortas (ex.: `0b0110` → `Some((1, 3))`) deslocam o endereço em `+4 * lo` e renumeram cada `Op::Extract(r, k)` para `k - lo`.
- **Novo passe `Module::trim_wide_raw_loads()` em `crates/victory-shader/src/emit/bitcode/opt.rs`:**
  - Executa em `Module::optimise(passes)` imediatamente após `drop_dead()` quando `passes & WIDE != 0`.
  - Restrito estritamente a chamadas `dx.op.rawBufferLoad.*` de buffers raw (`opcode == 139`, `args.len() == 6`, `elementOffset == Const::Undef` — nunca toca buffers estruturados), verificando que todos os usos sobreviventes são `Op::Extract(r, k)` com `k < 4` (preservando chamadas cuja flag de status `k == 4` de `CheckAccessFullyMapped` seja lida) e ajustando o alinhamento quando `4 * lo` não divide o alinhamento original.
  - Após qualquer encolhimento, roda `merge(passes)` e `drop_dead()` para dobrar endereços constantes (`100 + 4 → 104`) e eliminar somas/constantes mortas.
- **Correção crítica em `crates/victory-shader/src/emit/shader.rs`:**
  - Atualizado `let passes = super::shader_opt() & (opt::MODULE | opt::WIDE);` para que o bit `WIDE` realmente alcance `self.m.optimise(passes)` na tradução completa.
  - Como `translation_fingerprint()` inclui o hash-fonte de `victory-shader` e `shader_opt()`, o cache de shaders invalida automaticamente qualquer entrada antiga de `VICTORY_SHADER_OPT=127`.
  - Mantido `bitcode::opt::DEFAULT = ALL & !WIDE` (`63`) até confirmação visual ao vivo na RTX 4070 com `VICTORY_SHADER_OPT=127` (`[INCERTEZA]`).

### Pilar 2 — Paralelização 64-Threads de `CARD_COMPARE_WIDE` e Loteamento da `sync list` (`crates/victory-gpu/src/host.rs`)

- **Novo compute shader `CARD_COMPARE_WIDE` (`[numthreads(64, 1, 1)]`, 64 threads por bloco de 64 KiB):**
  - Despacha `groups = card_hash_dispatch_groups(pieces, true)` = `pieces.min(65_535)` workgroups (1 workgroup completo = 2 warps inteiros de 32 lanes por bloco de 64 KiB, iterando `i += groups` quando `pieces > 65.535`).
  - Cada lane `t ∈ 0..64` lê rajadas **100% coalescidas** de 1 KiB (`for (uint at = lo + t * 16u; at < hi; at += 1024u)` — **64 iterações** por bloco em vez de **4.096** leituras seriais!) usando semente diferenciada por lane.
  - Redução paralela em árvore (`groupshared uint4 acc[64]`, `s = 32, 16, 8, 4, 2, 1`) **não-comutativa** (rotação + multiplicação assimétrica de `o`), garantindo que a permutação de quaisquer dois blocos de 16 bytes entre lanes altere o digest de 128 bits.
  - Layout de entrada/saída (`hashes`, `differs`, modos `compare = 0 | 1 | 2` e compatibilidade com `CARD_FETCH`) 100% preservado.
- **Loteamento de cópias e barreiras na `sync list` (`host.rs::card_before`):**
  - Substituído o loop intercalado `Copy → Barrier → Dispatch` por buffer por **3 fases em lote**: (1) todos os `CopyBufferRegion`s de todos os shadows sujos, (2) uma única chamada `ResourceBarrier(&barriers)` agregando todas as transições `COPY_DEST → NON_PIXEL_SHADER_RESOURCE`, (3) `SetComputeRootSignature`/`SetPipelineState`/`SetComputeRootUnorderedAccessView(differs)` uma única vez seguida de todos os `Dispatch`es de hash em sequência — permitindo que os 46 SMs da RTX 4070 executem os hashes pequenos de buffers distintos em paralelo.
- **Switch `VICTORY_CARD_HASH_WIDE`:** ligado por padrão (`1`); `0` restaura o legado `CARD_COMPARE` (1 thread/bloco) para comparação A/B na inicialização (nunca alternável em tempo de execução para não invalidar hashes armazenados).

### Pilar 3 — Expansão Multi-Segmento do `VICTORY_INDIRECT_GATHER` e Telemetria/Limites de `Dispatch` Indireto > 65.535 (`crates/victory-gpu/src/{draw.rs, list.rs, indirect.rs, host.rs}`)

1. **Eliminação de falsos `gather_close()` (`draw.rs`):**
   - `may_store()` agora retorna `false` quando não há host pipeline (um draw descartado nunca executa na GPU).
   - `State::dispatch()` só limpa `window` e fecha o gather **após** todas as checagens de descarte (`is_skipped`, `walk_held`, `is_builder && !builder_runs()`, ausência de pipeline, falha de `bind`) e **somente** quando `stage.translated().stores == true` — evitando que `107–400` dispatches descartados/frame do BVH builder ou dispatches read-only fechem o gather desnecessariamente.
   - `State::execute_indirect()` fecha o gather somente quando `can_store == true` (não mais em draws read-only com `max > 1` ou count buffer).
2. **Corte preguiçoso multi-segmento `VICTORY_INDIRECT_GATHER_SPLIT` (`draw.rs`, `list.rs`, `host.rs`):**
   - Quando uma lista já fechou o gather após um dispatch real com escrita e encontra uma **rajada de draws indiretos dispersos** (`should_cut_for_gather`: `closed_misses >= 1`, `!window_hit`, `!window_walks`, `earlier_parts < MAX_GATHER_CUTS = 8`, `crate::queue::cuts() == true`), `list::maybe_cut_for_gather()` corta a lista em um novo `HostList` reciclado (sem `ValueWait`) e reaplica o estado de renderização via `State::replay`.
   - O novo segmento possui seu próprio `prelude()` com `uav_barrier()` inicial em `record_gather_as`, garantindo ordenação estrita após o dispatch do segmento anterior enquanto agrupa todos os draws subsequentes em **1 único passe compute** na mesma submissão (`VICTORY_JOIN_PARTS=1`).
   - Switch `VICTORY_INDIRECT_GATHER_SPLIT` (ligado por padrão `1` sempre que `VICTORY_INDIRECT_GATHER=1`; `0` desativa cortes de segmento). Telemetria de cortes/frame reportada na linha `indirect commands per frame`.
3. **Dispatches indiretos de compute > 65.535 grupos em X (`indirect.rs`, `host.rs`):**
   - O limite `D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION = 65.535` é imposto pelo hardware/API D3D12. Como shaders compute traduzidos de GFX10 indexam `dx.op.groupId.i32(0)` linearmente (`lower.rs:2370`), **não é válido** remodelar `(77.500, 1, 1)` para `(65.535, 2, 1)` (isso reexecutaria `groupId.x = 0..65.534` duas vezes sem alcançar `65.535..77.499`).
   - Adicionada função pura `compute_dispatch_x_chunks(groups_x)` (documentando o particionamento exato de excedente) e restaurada a telemetria GPU-side em `budget` (palavras 3 e 4, zeradas em `zero_card_budget`/`record_gathers` e copiadas de volta em `card_budget_out`), logando automaticamente `indirect compute dispatches: the largest X group count asked for ... exceeded 65535` sempre que o título ultrapassar `65.535` (filtrando lixo `> GROUPS`).
   - `[INCERTEZA]` Caso a telemetria restaurada na Fase 4 indique impacto visual real de dispatches compute `> 65.535` em X na cena 3D atual, a execução multi-chunk exigirá um user-data `USER_GROUP_X_OFFSET` somado a `groupId.x` em `victory-shader` + segundo `ExecuteIndirect` condicional na camada D3D12.

### Pilar 4 — Análise Empírica dos Métodos de Pipeline `slot=0x1c8` e `slot=0x218` (`crates/victory-gpu/src/{device.rs, root.rs}`)

- **Evidência empírica coletada nos logs da Rodada 3 (mundo 3D completo):**
  1. `slot=0x1c8` (vtable índice 57, `16.384+` chamadas no boot) e `slot=0x218` (vtable índice 67, `2.048+` chamadas no boot) recebem `(this, description, iid, out)` pedindo `ID3D12PipelineState`.
  2. Inspecionando `first_points_at` em ambas as assinaturas, `description[0]` aponta para o objeto COM `crate::root::RootSignature` do próprio Victory (`[vtable, refcount/kind, cap, ptr, len]`), confirmado agora em runtime por `root::blob_len_if_root()`.
  3. Os campos subsequentes em `description` são pares `(ptr, size)` de **blobs binários pré-compilados de estado de hardware do console e código de máquina AMD GFX10 bruto alinhado em 256/512 bytes**, e **não** containers DXBC/CDXIL padrão (`DXIL`/`ISGN`/`OSGN`).
  4. **Descoberta decisiva sobre draws descartados:** na Rodada 3 completa em mundo 3D, **0 draws/frame** foram descartados por pipelines nulos de `0x1c8`/`0x218` — ao receber `E_NOTIMPL` com `*out = null`, o título recua graciosamente para criação padrão via `CreateGraphicsPipelineState` / `CreateComputePipelineState` / `CreatePipelineState` (`create_stream`) com containers DXIL completos. Todos os `110–404` draws/frame descartados pertencem ao `XboxBvhBuilder` desligado (Fase 5) + 8 shaders DXIL recusados especificamente nomeados no log.
- **Alteração segura implementada:** `unknown_pipeline` continua retornando `E_NOTIMPL` com `*out = null` (sem fabricar layouts binários não verificados), agora reportando `root_sig_bytes` via leitura segura pelo kernel (`root::blob_len_if_root`) e expondo o contador atômico `device::unknown_pipeline_calls()` para diagnóstico e testes.
- **`[INCERTEZA]`:** A semântica exata de cada sub-blob de registradores de hardware dentro dos descritores pré-compilados de `0x1c8` (gráfico) e `0x218` (compute) é privada do driver do console e permanece não documentada; implementação direta desses slots só seria necessária caso algum título deixasse de fornecer o fallback DXIL padrão.

---

## 3. Switches de Ambiente da Fase 4

| Variável | Padrão | Valores | Função |
|---|---|---|---|
| `VICTORY_SHADER_OPT` | `63` | `127` (ativa `WIDE` + `trim_wide_raw_loads`) | Habilita agrupamento de `rawBufferLoad` com encolhimento de dwords mortas (aguarda validação visual da água na RTX 4070 antes de virar padrão). |
| `VICTORY_CARD_HASH_WIDE` | **`1`** | `1` (64 threads/bloco) \| `0` (legado 1 thread/bloco) | Controla `CARD_COMPARE_WIDE` no startup (nunca alternar durante a execução). |
| `VICTORY_INDIRECT_GATHER_SPLIT` | **`1`** | `1` (corte preguiçoso multi-segmento) \| `0` (sem corte) | Permite reabrir `VICTORY_INDIRECT_GATHER=1` após dispatches/stores intermediários na mesma command list (até `MAX_GATHER_CUTS = 8`). |

---

## 4. Verificação Automatizada e Resultados Reais ao Vivo (RTX 4070 12 GB)

- **Testes unitários e de integração adicionados na Fase 4 (workspace: 635 passed, 0 failed, 12 ignored):**
  - `victory-shader`: `wide_raw_load_trim_matrix`, `trim_wide_raw_loads_shrinks_trailing_and_leading_dead_dwords` (`opt.rs`), e `scalar_buffer_load_dead_trailing_dword_at_view_end` (`emit/mod.rs`, validado por `dxil.dll` e executado no adaptador WARP com `VICTORY_SHADER_OPT=127`).
  - `victory-gpu`: `warp_card_compare_wide_detects_single_byte_and_lane_swaps`, `warp_indirect_compute_over_65535_clamps_and_reports_telemetry` (`indirect.rs`, executados em WARP), e `unknown_pipeline_recognises_root_signature_in_first_descriptor_word` (`device.rs`).
  - `/tests/phase4_gpu_opt.rs`: 5 testes de integração cobrindo todos os 4 pilares da Fase 4.

### Resultados Empíricos ao Vivo (`live-run-phase4.log` vs `live-run-phase3-round3.log`)

Sessão real no PC alvo (**i7-12700KF | RTX 4070 12 GB | 32 GB RAM**) com `VICTORY_CARD_HASH_WIDE=1`, `VICTORY_INDIRECT_GATHER_SPLIT=1` e `VICTORY_SHADER_OPT=127` (**0 erros, 0 panics, 0 `device removed`**; `3.042` shaders traduzidos e gravados no cache em disco para `OPT=127`):

| Métrica (Mundo 3D steady-state, `0 pipelines made`) | Fase 3 Rodada 3 (Baseline) | **Fase 4 (Ao Vivo)** | Variação |
|---|---|---|---|
| **GPU `our send-and-hash lists` (1.500–3.500 draws)** | `18,82 ms` | **`4,80 ms`** | **`-74,5%` (3,9× mais rápido)** |
| **GPU `our compare lists` (1.500–3.500 draws)** | `5,31 ms` | **`1,83 ms`** | **`-65,5%` (2,9× mais rápido)** |
| **GPU `all other lists` / jogo (1.500–3.500 draws)** | `28,9 ms` (`2.580` draws) | **`27,6 ms`** (`2.747` draws) | **`-4,5%` com +6,5% mais draws** |
| **GPU Total (1.500–3.500 draws)** | **`53,0 ms`** | **`34,2 ms`** | **`-35,5%` (`-18,8 ms` de GPU!)** |
| **GPU Total — cenas pesadas (`> 3.500` draws)** | **`68,7 ms`** (`sh 22,12`, `cmp 6,09`, `jogo 40,5`) | **`43,7 ms`** (`sh 6,16`, `cmp 1,99`, `jogo 35,5`) | **`-36,4%` (`-25,0 ms` de GPU; `-5,0 ms` no jogo!)** |
| **GPU Idle (`card: idle`)** | `23,5–30,1 ms` | **`51,1–73,2 ms`** | **GPU sobrando; teto atual de FPS é 100% CPU `submit thread` (`68–96 ms`)** |
| **Frames longos 3D (sem compilação de pipeline)** | `314,0 ms` (`sh 46,63`, `cmp 13,81`) | **`247,0 ms`** (`sh 12,51`, `cmp 4,22`) | **`-21,3%` (`-67,0 ms`)** |
| **Indirect Gather (`Gathered` / `Stopped` / `Cuts`)** | `504` / `710,9` / `0,0` | **`1.420` (+182%)** / **`187,8` (-73,6%)** / **`8,5–15,4` cuts/f** | **-73,5% clamps inline de draw** |
| **Compute indireto `> 65.535` em X (telemetria)** | sem contador | **`86.800–96.864` grupos**, **`0,33–1,67`/frame** | Confirmado ao vivo (`~1` dispatch/frame truncado) |
| **Slots `0x218` / `0x1c8` (`root_sig_bytes`)** | não verificado em runtime | **`Some(1304)` (`0x218`), `Some(1328)`/`Some(112)` (`0x1c8`)** | 100% confirmado em runtime; 0 drops por pipeline nulo |

### Diagnóstico das Observações Visuais e de Desempenho

1. **Engasgos iniciais:** esperados na primeira execução após alterar `victory-shader` + `VICTORY_SHADER_OPT=127` (`3.042` shaders traduzidos e persistidos no cache em disco; nas próximas execuções não recompilam). Nas janelas finais pós-aquecimento (`2.100–3.057` draws, `0 pipe made`), o jogo rodou a **`74–86 ms` (`11,6–13,5 FPS`)** com GPU total de apenas `~28–38 ms`.
2. **Por que o ganho de FPS ainda foi contido apesar de `-18,8` a `-25,0 ms` de economia na GPU:** a RTX 4070 agora completa o frame inteiro em **`34,2–43,7 ms`** e permanece **ociosa por `51,1–73,2 ms`** aguardando a CPU (`submit thread`, `68–96 ms`, dominada por `copies` + `copy-back`). Ou seja, a Fase 4 tirou a GPU do caminho crítico rumo aos 30 FPS (`33,3 ms`).
3. **Iluminação:** houve melhora visível na iluminação interna do prólogo e **nenhuma regressão visual do `WIDE`** (`VICTORY_SHADER_OPT=127`). Os personagens ainda escuros/pretos em áreas sombreadas são causados diretamente pela ausência do ray tracing de iluminação indireta/sombras (`XboxBvhBuilder` desligado), que é exatamente o objetivo da **Fase 5**.
4. **`[INCERTEZA]` sobre dispatches compute `> 65.535`:** a telemetria confirmou `0,33–1,67`/frame pedindo `86.800–96.864` grupos em X; eventual execução multi-chunk exigirá `USER_GROUP_X_OFFSET` em `victory-shader` + segundo `ExecuteIndirect` condicional caso demonstre impacto visual após a Fase 5.

