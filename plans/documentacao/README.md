# Índice de Documentação de Funcionalidades (`/plans/documentacao`)

Esta pasta armazena a documentação técnica detalhada de cada funcionalidade criada, editada ou implementada no projeto, conforme estabelecido nas diretrizes de engenharia.

## Padrão de Documentação por Funcionalidade

Cada arquivo `.md` criado nesta pasta deve conter:
1. **Contexto e Motivação:** Qual problema de porting, desempenho (CPU/GPU/Memória) ou renderização a funcionalidade resolve.
2. **Arquivos e Módulos Alterados:** Lista de crates e arquivos modificados com explicação das decisões arquiteturais.
3. **Variáveis de Ambiente / Configurações:** Switches `VICTORY_*` introduzidos ou alterados (se houver).
4. **Testes Adicionados em `/tests`:** Descrição dos casos de teste criados na suíte de testes e como executá-los.
5. **Resultados de Verificação e Métricas:** Status de verificação (`Verified`, `Partially verified`, `Not verified`), resultados de testes e impacto medido.
6. **Incertezas e Limitações (`[INCERTEZA]`):** Qualquer ponto que dependa de validação empírica adicional no hardware alvo.

## Documentos Registrados

- [`fase0-baseline-e-suite-de-testes.md`](fase0-baseline-e-suite-de-testes.md) — Fase 0: Estruturação da Suíte de Testes em `/tests`, Correção de Corrida WARP em Indirect Clamp, Higienização do Log de Diagnóstico e Lints do Clippy.
- [`estabilidade-vram-e-retire.md`](estabilidade-vram-e-retire.md) — Fase 1: Estabilidade da GPU (Lifetimes, `retire`/`bury` com `queue2`, `KeptResource`, Aliasing/UAV/RTV Retention, Hardening de `texback`, Gestão de VRAM 12 GB e Fix do Crash Paralelo `0xc0000005`).
- [`otimizacao-submit-thread-e-copyback.md`](otimizacao-submit-thread-e-copyback.md) — Fase 2: Cache de Blocos Ausentes por Evento (`VICTORY_ABSENT_ONCE`), Copy-Back Seletivo Adaptativo (`VICTORY_SELECTIVE_BACK`) e Afinidade de Threads / DirectStorage para Intel i7-12700KF (8P+4E).
- [`otimizacao-streaming-xmem.md`](otimizacao-streaming-xmem.md) — Fase 3: Eliminação de Stutters de Streaming (`xmem::map_alias`, Views Persistentes, Bitmap de Commit, Lote em `CopyPageMappingsBatchX`, Orçamento de Texturas).
- [`otimizacao-gpu-shaders-e-indirect.md`](otimizacao-gpu-shaders-e-indirect.md) — Fase 4: Otimização de GPU (`WIDE` fix, `CARD_COMPARE_WIDE` 64-threads, `VICTORY_INDIRECT_GATHER` Multi-Segmento, Slots `0x1c8`/`0x218`).
- [`ray-tracing-e-iluminacao.md`](ray-tracing-e-iluminacao.md) — Fase 5: Ray Tracing End-to-End em `wave32` (52/52 BVH Builder, 64/64 Traversal, Pré-Mapeamento Limitado, GPU-only BVH Default, Rehash Pós-Quarentena, Reciclagem de Janelas).
- [`../../plano-iguala-ao-nvidia-fork.md`](../../plano-iguala-ao-nvidia-fork.md) — Plano de Paridade com Fork NVIDIA (TTA-Tony-Theft-Auto-NVIDIA): Fases A-E para atingir 26-30 FPS + Frame Gen.
- [`../plano-conclusao-projeto.md`](../plano-conclusao-projeto.md) — Plano Diretor de Engenharia e Conclusão do Projeto (Fases 0 a 6).
- [`../../description.md`](../../description.md) — Descrição Técnica Completa e Estado Atual do Projeto.
