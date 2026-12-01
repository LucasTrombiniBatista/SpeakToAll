# SpeakToAll — Diretório Oficial do Site & FigCraft (`site/`)

Este diretório centraliza o arquivo de design oficial do **FigCraft**, os tokens exportados e o site interativo completo da aplicação **SpeakToAll**.

## Estrutura do diretório (`site/`)

- `speaktoall.figcraft` — Arquivo nativo do FigCraft com **2 páginas**:
  - **Página 1 (`01 · Design System & Identidade`)**: Escala tipográfica (`Geist Sans` + `Geist Mono`), paleta semântica dual (`Papel & Tinta` Light / `Estúdio Noturno` Dark), regra da marca (`--sta-onair` exclusivo para gravação), estados da pílula do overlay e componentes base (`StatusPill`, `ButtonPrimary`, `Keycap`).
  - **Página 2 (`02 · Landing Page & GitHub`)**: Dois exemplos completos de Landing Page (`Exemplo 1 · Estúdio Noturno Dark` e `Exemplo 2 · Papel & Tinta Light`) conectados por fluxos de protótipo interativos, com ícones em formato de pílula, capturas reais de todas as abas (`docs/media/*.png`), vitrine de vídeos/GIFs (`ditado.gif`, `tour.gif`, `tema.gif`) e pipeline completo vinculado ao GitHub (`LucasTrombiniBatista/SpeakToAll`).
- `tokens.figcraft.css` — Variáveis CSS geradas diretamente das coleções `STA Theme` (Light/Dark) e `STA Tokens` do FigCraft.
- `variables.figcraft.json` — Tokens e estilos de texto exportados do FigCraft em JSON.
- `page-01-design-system.png` — Renderização em alta definição da Página 1 do FigCraft.
- `page-02-landing-dark.png` — Renderização do Exemplo 1 (Landing Page Dark Studio) da Página 2.
- `page-02-landing-light.png` — Renderização do Exemplo 2 (Landing Page Light Editorial) da Página 2.
- `page-02-hero-motion.png` — Renderização do hero "motion" fullbleed da Página 2 (frame `Exemplo 3 · Hero Motion — Fullbleed`), com blob vermelho ON AIR, grain, headline gigante escalonada e seta desenhada à mão.
- `index.html` — Site real e interativo construído a partir do design do FigCraft, permitindo alternar entre os layouts/exemplos, testar a pílula de gravação `F9` ao vivo, assistir aos vídeos/GIFs (`ditado.gif`, `tour.gif`, `tema.gif`), alternar todas as telas da aplicação em modo claro/escuro e navegar pelo fluxo vinculado ao GitHub.

## Hero "motion" (referência do usuário)

O topo da landing page segue o estilo da referência enviada (Jack Jeschke): fundo preto fullbleed, blob radial vermelho (`#FF3B30` → `#6E0A0B`, a regra ON AIR da marca) sangrando pelo canto superior esquerdo com textura de grain SVG, headline gigante em 3 linhas escalonadas e maiúsculas (com split de cor em cobalto `#5E8CFF` e pixels glitch), seta desenhada à mão, pílulas de status no rodapé e indicador de scroll.

- **FigCraft**: frame `Exemplo 3 · Hero Motion — Fullbleed` na Página 02 (`site/speaktoall.figcraft`).
- **HTML**: seção `.hero-motion` em `site/index.html`.
- **Variações para avaliação** (botões do dock superior ou links diretos):
  - `index.html#ex1` — Blob vermelho ON AIR + tema escuro.
  - `index.html#ex2` — Blob cobalto + tema claro (Papel & Tinta).
  - `index.html#ex3` — Headline "SEGURE F9 / O TEXTO NASCE / NO CURSOR." + tema escuro.
