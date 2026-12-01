# SpeakToAll — Diretório Oficial do Site (`site/`)

Este diretório centraliza os tokens exportados e o **site único e interativo** da aplicação **SpeakToAll**.

## Estrutura do diretório (`site/`)

- `index.html` — **Site único** construído sobre o design system do projeto: hero fullbleed com vidro cobalto que se expande gradualmente (efeito glass estilo Apple), headline em 3 linhas, waveform de voz animado, transcrição ao vivo (typewriter), marquee ticker, vitrine de vídeos/GIFs reais (`docs/media/ditado.gif`, `tour.gif`, `tema.gif`), Bento Grid com capturas reais das abas em claro/escuro, arquitetura e fluxo vinculado ao GitHub (`LucasTrombiniBatista/SpeakToAll`) e página de Design System (tipografia, paletas e componentes).
- `tokens.figcraft.css` — Variáveis CSS de tema (`STA Theme`: Light/Dark) e tokens de raio/espaçamento.
- `variables.figcraft.json` — Tokens e estilos de texto em JSON.
- `speaktoall.figcraft` — Arquivo de design (FigCraft) usado como base visual durante a criação.
- `page-01-design-system.png`, `page-02-landing-dark.png`, `page-02-landing-light.png`, `page-02-hero-motion.png` — Renders de preview.

## Hero — vidro cobalto em expansão

O topo da landing page tem um hero fullbleed em tema escuro com:

- **Vidro cobalto** atrás da headline — um disco translúcido com `backdrop-filter: blur + saturate`, brilho especular e borda iluminada (efeito glass estilo Apple), que **se expande gradualmente** (`scale(0.35) → 1`) ao carregar e depois respira suavemente em loop.
- **Headline** `SUA VOZ. / VIRA TEXTO. / SEM SAIR DO PC.` em 3 linhas escalonadas, reveladas por máscara (clip-path).
- **Waveform de voz** animado (26 barras) + **transcrição ao vivo** (typewriter que alterna frases reais).
- **Marquee ticker** na base, grain vivo e seta desenhada à mão.
- Tudo respeitando `prefers-reduced-motion` (colapsa para aparecer junto, sem movimento).
