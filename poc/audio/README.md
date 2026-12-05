# PoC de áudio em Rust (Fase 0, decisão D3)

CLI independente que valida, fora do Electron, o que `src/renderer/common/audio.js`, `pcm-worklet.js` e o overlay
fazem hoje: microfone, som do sistema (loopback), reunião, corte de silêncio e decodificação de arquivos.
Nada fora de `poc/audio/` foi alterado. Não é código de produção.

## Como rodar

```powershell
cd poc/audio
cargo test                 # 30 testes unitários (sinais sintéticos; não abrem dispositivo)
cargo clippy --all-targets # sem avisos
cargo build --release      # primeira compilação ~2 min
$exe = ".\target\release\speaktoall-audio-poc.exe"

& $exe list
& $exe mic --device "wasapi:{0.0.1.00000000}.{...}" --secs 5 --out mic.wav   # id exato OU nome
& $exe loopback --secs 5 --out loop.wav
& $exe meeting --secs 10 --out reuniao.wav   # gera reuniao.wav (estéreo L=mic R=sistema) e reuniao.mix.wav (mono p/ Whisper)
& $exe decode entrada.mp3 --out saida.wav    # mp3, m4a (AAC-LC), wav, ogg/vorbis, flac, mkv
```
`--no-normalize` desliga a normalização. Todas as saídas são WAV PCM16 16 kHz.

## Arquitetura (revisada após a revisão do Opus)

| Peça | Como funciona |
|---|---|
| **Thread de áudio** (`capture::AudioHandle`) | Uma thread é dona de todos os `cpal::Stream` e do cache de dispositivos; recebe comandos por canal (`Open`, `Close`, `List`). `open()` espera no máximo **5 s**; em timeout devolve erro e **recusa novas aberturas** até a pendente terminar. A thread nunca é morta; se a abertura tardia chegar depois que o chamador desistiu, o stream é fechado. |
| **Callback de tempo real** | Só converte o formato de amostra para f32 direto dentro do ring SPSC (**rtrb**), sem alocação nem lock, e empurra um `Packet {t_ns, frames}` num segundo ring. Ring cheio descarta o **pacote inteiro** e conta `overruns` (o timestamp do próximo pacote revela a lacuna). A conversão de formato (F32/I16/I32/U16 -> f32) é a única coisa além da cópia; downmix, reamostragem e posicionamento rodam na thread consumidora. |
| **Reabertura** | Erro de stream (ex. `DeviceNotAvailable`, mic USB desplugado) ou **troca do dispositivo padrão do Windows** (ver abaixo) marca a fonte como morta; a thread de áudio reabre com **backoff** (200 ms, dobrando até 5 s), fora do laço de mixagem. O consumidor recebe o novo `Link` por canal, fecha o reamostrador antigo e segue (a taxa pode mudar). |
| **Cache de dispositivos** | Enumeração só na primeira abertura, no `list` e quando um dispositivo pedido não é achado ou a reabertura falha. Id comparado com `eq_ignore_ascii_case`. |
| **Reamostrador** (`dsp::StreamResampler`) | rubato `FftFixedIn` com `process_into_buffer` (buffers pré-alocados). Descarta os primeiros `output_delay()` quadros, descarrega a cauda com `process_partial` e trunca o TOTAL a `round(entrada * to/from)`. Testes: comprimento exato (+-1) para 6 combinações de taxa, alinhamento de fase (seno 1 kHz, erro rms < 0,02) e posição de impulso. |
| **Decode** (`decode.rs`) | Pacote a pacote -> reamostrador -> `WavSink` em disco (i16 incremental; nada acumulado em RAM). `ResetRequired` recria o decoder; mudança de taxa/canais no meio do arquivo fecha o reamostrador e cria outro. |

### Reunião: duas trilhas, mic como relógio mestre, deriva corrigida por PI

- O WAV da reunião é **estéreo 16 kHz, L = microfone, R = sistema**, gravado em streaming (diarização "eu / eles", mixagem refeita depois).
- Cada pacote tem a hora de captura (`InputCallbackInfo::timestamp().capture`). Como o `StreamInstant` do cpal só permite
  diferença dentro do mesmo stream, cada stream ancora o primeiro pacote no relógio de parede
  (`agora - (callback - capture)`) e soma as diferenças seguintes. Erro entre fontes: alguns ms (jitter do primeiro callback).
- **Mic = trilha contígua** (`Role::MicMaster`). O timestamp só detecta descontinuidade REAL (> 100 ms: reabertura, overrun):
  lacuna vira zeros, sobreposição descarta o começo do pacote. Nada de correção por pacote no mic.
- **Mapa QPC -> mic** (`dsp::ClockMap`): regressão linear com esquecimento (janela ~2 min) sobre os pares (hora de captura do
  pacote do mic, posição dele na trilha). A inclinação (1 ± ppm) é o relógio do mic em relação ao QPC.
- **Loopback = seguidor** (`Role::SysFollower`): cada pacote é posicionado no domínio do mic pelo mapa. O erro
  `e = posição desejada - posição atual da saída` entra num controlador **PI** (`PiCtl`, kp 0,05/s, ki 5e-4/s², limite ±600 ppm)
  que ajusta a razão do reamostrador sinc (`SincFixedIn::set_resample_ratio_relative`, com rampa). Não descarta nem insere
  amostras, **exceto em saltos > 100 ms** (`FollowerSync::step` devolve `Zeros(n)` ou `Drop(n)`): por exemplo, o loopback do
  WASAPI não entrega pacotes durante silêncio, e esse buraco vira zeros na posição certa.
- **Heartbeat** do loopback (50 ms): enquanto não chegam pacotes, a trilha do sistema é completada com zeros até a posição do
  mic menos 150 ms, **no mesmo domínio** da posição usada pelo PI (`out_position`, saída do reamostrador + fila de entrada).
  O mic **não** tem heartbeat por relógio de parede (comparar o relógio de parede com o do mic inseriria zeros por deriva);
  travas do mic aparecem como lacuna pelo timestamp do pacote seguinte e o fim da gravação completa até `--secs`.
- **Teste de 4 h** (`drift_4h_plus_minus_200ppm_needs_no_drop_or_pad`): simula mic e loopback com relógios +-200 ppm (5 combinações,
  incluindo 400 ppm relativos), jitter de +-0,5 ms nos timestamps e âncora do loopback errada em 3 ms. Resultado: **0 amostras
  inseridas e 0 descartadas**, erro máximo < 20 ms depois de 10 min e < 10 ms no final.
- **Mixagem offline** (`mix_stereo_wav_to_mono`): cada trilha é normalizada **separadamente** (ganho próprio, -20 dBFS) e
  só então somada com `clamp((mic + sistema) * 0,6)`, em streaming; depois uma normalização final do mono. Evita que um mic
  baixo suma ao lado do som do sistema (teste: mic 0,005 e sistema 0,4 -> ganhos x10 e < x0,5).
- Resultado em `<nome>.mix.wav`, a entrada pronta para a transcrição.

### Normalização antes do Whisper

`dsp::agc_gain`/`LevelMeter`: leva o RMS dos trechos ativos a **-20 dBFS**, com teto de **+20 dB**, piso 0,25 e proteção de pico
(0,98). "Ativo" é relativo ao próprio sinal: bloco de 2048 acima de `max(1e-3, 10% do bloco mais alto)`; sem nenhum bloco acima
de 1e-3 (-60 dBFS) o ganho é 1 (ruído não é amplificado). Em arquivo são duas passadas em streaming (`normalize_wav_file`). O mic
cru é bem mais baixo que o áudio do Chromium (que tinha AGC), então isso substitui o ganho perdido.

**Ditado: normaliza ANTES de cortar o silêncio** (`dsp::prepare_dictation`; ditado limitado a 10 min, `MAX_DICTATION_SECS`).
`SILENCE_RMS` (0,006) foi calibrado para o áudio processado do Chromium; sem AEC/NS/AGC, fala baixa do mic cru pode ter RMS
abaixo disso e seria cortada como silêncio. Normalizando primeiro, o limiar 0,006 passa a valer sobre o sinal já em -20 dBFS
(teste `quiet_dictation_is_not_trimmed_away`: seno de RMS 0,0042 é preservado; o corte antigo apagava tudo; ruído de 3e-4 continua
sendo silêncio). Efeito colateral: o ruído de fundo também sobe com o ganho, então pausas ruidosas podem não ser aparadas.
Recalibrar com gravações reais na Fase 1. O `SILENT_RMS` (1e-4, detecção de mic mudo) é do domínio digital e continua válido.

### `is_all_zero` x `overlay.js`

O overlay usa `levels.some(lv => lv > 1e-4)` onde cada `lv` é o **RMS de um bloco de 128 ms (2048 amostras)**. O PoC antigo
usava pico por amostra. Agora `is_all_zero` usa exatamente o mesmo critério (RMS por bloco de 2048 > 1e-4), com teste: ruído
constante de 5e-5 é "mudo" e um clique isolado de 0,01 não é.

### Downmix do mic

Canal de **maior energia** por bloco, com histerese (só troca se tiver mais de 2x a energia do atual), em vez da média: array
de microfones/headsets que só preenchem um canal perderiam 6 dB (e as fases opostas se cancelariam). Loopback e arquivos usam a média.

## Escolhas técnicas

| Item | Escolha | Por quê |
|---|---|---|
| Mic e loopback | **cpal 0.17** (WASAPI) | Abrir um dispositivo de **saída** como entrada liga `AUDCLNT_STREAMFLAGS_LOOPBACK` sozinho: uma dependência, um caminho. A crate `wasapi` daria mais controle (formato fixo, captura por processo, `QPCPosition`), não foi necessária. |
| Id estável | `Device::id()` do cpal 0.17 | ID do endpoint MMDevice (`wasapi:{0.0.1.00000000}.{guid}`), sobrevive a reinício e a desplugar/replugar. O 0.15 não tinha. |
| WAV | hound, PCM16 | Escrita incremental (`WavSink`); conversão igual ao `encodeWav` do JS. Sempre grava, mesmo vazio. |
| Decodificação | symphonia 0.5 (mp3, isomp4/aac/alac, ogg/vorbis, flac, wav/pcm, **mkv**) | Ver cobertura abaixo. |

### Algoritmos portados do JS

- **Corte de silêncio** (`trim_silence`): blocos de 2048, limiar 0,006, folga de 2 blocos (~256 ms).
- **Zeros no início**: 700 ms, reabre o dispositivo uma vez, depois imprime `mic sem sinal` (o WAV é escrito do mesmo jeito).
- **Dispositivo exato com fallback**: id exato, nome exato, nome contendo; se não achar, avisa e usa o padrão.
- **Barras de nível**: a cada ~50 ms, mesma curva do `drawBars`. No app real vira evento Tauri.

## Cobertura de decodificação

| Formato | Situação |
|---|---|
| wav, mp3, flac, ogg/vorbis, m4a/AAC-LC, mkv/webm com vorbis/flac/aac/mp3 | Funciona (testado com arquivos gerados pelo ffmpeg, ver abaixo). |
| **Opus** (`.opus`, webm/ogg com Opus, mensagens de voz do WhatsApp) | **Não suportado** pelo symphonia 0.5. O PoC detecta e falha com mensagem clara. |
| **HE-AAC** (AAC com SBR/PS) | **Não suportado**; detectado pelo AudioSpecificConfig (objeto 5/29) e recusado com mensagem clara em vez de gerar áudio na taxa errada. |
| Outros codecs sem decoder | `Unsupported` do symphonia vira "codec não suportado (...)". |

### Decisão para o usuário: como cobrir Opus/HE-AAC (NÃO implementado)

1. **Sidecar ffmpeg** (exe separado chamado pelo app): cobre tudo, mas é um executável **não assinado** de ~80 MB; com o
   **Smart App Control** do Windows 11 ligado, executáveis sem assinatura/reputação podem ser bloqueados. Só serve se assinarmos
   o binário ou o usuário o instalar. Por isso não foi adicionado.
2. **libopus via crate** (`audiopus`/`opus` + demux ogg/webm pelo symphonia): cobre Opus (o caso comum de áudio de mensageiros),
   compila uma biblioteca C (cmake) no build e entra no mesmo binário assinado. Não cobre HE-AAC.
3. **Aceitar a limitação** e mostrar o erro claro ao usuário (convertê-lo antes). O mais barato; recomendo começar por
   aqui e fazer (2) se Opus aparecer nos arquivos reais dos usuários.

## Cancelamento de eco / ruído (substitui o AEC/NS/AGC do Chromium)

- **Recomendado: modo de comunicação do Windows.** Abrir o stream de captura com
  `IAudioClient2::SetClientProperties` e `AudioCategory_Communications` faz o driver aplicar os efeitos de comunicação do
  próprio sistema (AEC, supressão de ruído, AGC do APO "Voice Capture DSP"), sem código de DSP nosso. Precisa de chamada
  direta à API (o cpal 0.17 não expõe): na crate `wasapi` ou via `windows` antes de `Initialize`. Efeito depende do driver
  (Intel SST/Realtek têm APOs; alguns dispositivos ignoram). Cuidado: a categoria de comunicação também faz o Windows
  reduzir o volume de outros apps (ducking), configurável pelo usuário.
- **Mais tarde, se o item acima não bastar:** `webrtc-audio-processing` (o mesmo motor do Chromium) aplicado na thread
  consumidora a quadros de 10 ms. Precisa do sinal de referência (loopback) para o AEC; dá para alimentar com a trilha do sistema que
  o modo reunião já captura. Custo: dependência C++ no build.
- Para ditado puro (sem som tocando) NS+AGC bastam e o Whisper tolera bem ruído; a normalização acima já cobre o ganho.

## Troca do dispositivo padrão do Windows

`notify.rs` registra um `IMMNotificationClient` (windows-rs, `#[implement]`) na thread de áudio e publica
`OnDefaultDeviceChanged(flow, role)` num canal. Só o papel `eConsole` é considerado (os outros disparam eventos redundantes).
A decisão é a função pura `dsp::follows_default_change(kind_is_mic, spec_is_default, flow_capture, console)`, com teste
(tabela de casos): mic aberto como "padrão" reabre quando muda o padrão de **captura**; o loopback (sempre padrão) reabre quando muda
o de **renderização**; mic fixado em id/nome específico, ou mudança do outro fluxo, não reabre. Os slots afetados são marcados como
mortos e a thread de áudio os reabre pelo caminho normal (backoff 200 ms, cache atualizado). Não verificado em máquina real.

## Robustez da thread de áudio

- `BusyGuard` (Drop) limpa a flag `busy` ao fim da abertura **e em caso de pânico** (unwinding); a thread também a limpa ao sair.
- Ordem no ring: o produtor escreve as amostras ANTES do metadado; o rtrb usa Release/Acquire por ring, então quem enxerga o
  metadado enxerga as amostras. O consumidor tem `debug_assert!` disso e, se mesmo assim faltar dado, esvazia o ring e conta
  `desyncs` em vez de desalinhar as trilhas.
- `rust-version = "1.88"` no `Cargo.toml` (usa `slice::as_chunks`).

## Estratégia de id de dispositivo e migração do `micDevice`

- **Novo id**: string do cpal (`wasapi:{0.0.1.00000000}.{guid}`), guardada em `settings` junto com o **nome** (sempre os dois).
  Na abertura: id exato (sem diferenciar caixa), senão nome, senão padrão com aviso.
- **Id antigo do Chromium**: o `deviceId` de `enumerateDevices()` é um hash opaco, salgado por origem; **não dá para derivar
  o endpoint do Windows a partir dele**. Migração proposta:
  1. Na primeira execução da versão Tauri, a janela de Configurações chama `navigator.mediaDevices.enumerateDevices()` uma vez
     (WebView2 mantém o mesmo perfil/origem?  Se a origem mudar, o hash muda: verificar) e acha o `label` do `micDevice` salvo
     (labels só aparecem com permissão de mídia concedida).
  2. Casar o label por **nome** com a lista do Rust (`list`). O Chromium acrescenta prefixos como `Padrão - ` / `Comunicações - `
     e às vezes o fabricante entre parênteses; normalizar (sem prefixo, sem caixa) e comparar por "contém" (o `match_device` já faz).
  3. Gravar id novo + nome e apagar o antigo. Sem casamento: usar o padrão e deixar o usuário escolher.
- Se o app Electron já guarda o label, a etapa 1 não é necessária (a verificar em `src/main`).

## Resultados reais

### Primeira rodada (áudio saudável; versão anterior do código, antes da refatoração)

Dispositivos: entrada `Grupo de microfones` (Intel Smart Sound, 48 kHz); saídas `Altofalantes` (Realtek) e `ARZOPA` (HDMI, padrão, 48 kHz).

`list`:
```
  id=wasapi:{0.0.1.00000000}.{be58fa95-35e9-4d04-9833-fccae0b58b30}   nome=Grupo de microfones [padrão]
  id=wasapi:{0.0.0.00000000}.{beab47b3-929a-440d-98c1-b87b53d68bbe}   nome=Altofalantes
  id=wasapi:{0.0.0.00000000}.{fe7b3cdf-7e7e-4aae-9b46-59fe6384a33d}   nome=ARZOPA [padrão]
```
`loopback --secs 5` tocando um seno de 440 Hz (SoundPlayer) a partir de ~1,5 s: `rms final=0.4685 pico=0.830` (limiar 0,006): o loopback funciona.
`mic --secs 2` em silêncio ambiente: `rms final=0.0059 pico=0.029`, 1,74 s depois do corte. CPU: ~0,09 s de processo em 5 s de loopback (~2% de um núcleo).

### Rodada desta revisão (SEM abrir dispositivo, por pedido: o serviço Windows Audio estava degradado)

- `cargo test`: **30 passam** (sinais sintéticos: reamostragem com comprimento exato e fase, trim, zeros por RMS de bloco,
  mixagem, downmix por canal, AGC, posicionador com deriva rápida/lenta e lacunas, trilhas duplas, WAV, mix+normalização de
  arquivos em streaming, casamento de id/nome, detecção de Opus/HE-AAC).
- `cargo clippy --all-targets`: sem avisos (os 2 anteriores foram corrigidos).
- `decode` (build de debug, só arquivos; seno de 440 Hz, 44,1 kHz): wav 6,00 s, mp3 3,03 s, m4a 3,04 s, ogg 3,01 s, flac 3,00 s,
  mkv (flac) 3,00 s e mkv (vorbis) 3,01 s, todos 16 kHz mono com `rms=0.1000` após normalização (ganho x0,29 sobre o original
  de rms 0,35). `.opus` falha com "codec Opus não suportado pelo symphonia 0.5".
- **Não foram verificados com dispositivo real**: `list`, `mic`, `loopback`, `meeting`, a thread de áudio, o ring RT, a reabertura
  com backoff, o timeout de abertura e o alinhamento por timestamp do cpal (em particular se o `capture` do WASAPI entrega
  `duration_since` monotônico e razoável). O código compila e a lógica pura está testada; o resto precisa de máquina com áudio saudável.

## Problemas conhecidos / não verificado

1. **Instabilidade do WASAPI na máquina de desenvolvimento** (build 26300 Insider, Intel SST + ARZOPA): na primeira rodada
   `build_input_stream` demorou de 3,5 s a ~100 s e depois o serviço *Windows Audio* caiu (evento 7031), passando a falhar com
   `0x800706CC` e `0x80040154`. Alguns testes foram interrompidos à força no meio da abertura, o que pode ter contribuído. Causa
   desconhecida (cpal vs ambiente). A thread de áudio com timeout e recusa de nova abertura existe justamente por isso.
2. Tom gerado de pico 0,49 foi medido no loopback com pico 0,83; não investigado (efeitos de áudio do driver?).
3. Troca do dispositivo padrão tratada por `IMMNotificationClient` (não testada em hardware). Dispositivo FIXADO que some depende
   do erro do stream para reabrir.
4. O alinhamento entre mic e loopback depende do timestamp `capture` do cpal e da âncora no relógio de parede (ver acima). O PI e o `ClockMap` foram validados só por simulação (4 h, +-200 ppm); os ganhos (kp, ki) podem precisar de ajuste com timestamps reais, que têm jitter diferente do simulado.
5. O corte de silêncio usa limiar do Chromium sobre áudio cru (ver recalibração). O `mic` mantém a gravação na RAM
   (ditado curto); só `meeting` e `decode` são em streaming de disco.
6. AEC/NS não implementados (ver seção própria).

## Checklist manual (máquina com áudio saudável)

- [ ] `list`, `mic`, `loopback` com tom, e `meeting` de 10 s com fala + som: conferir que `reuniao.wav` tem L e R coerentes,
  `reuniao.mix.wav` com rms ~0,1 e duração igual a `--secs`.
- [ ] **Discord segurando o mic** em modo exclusivo: abrir o mic deve falhar com erro claro, ou entregar zeros -> reabertura -> `mic sem sinal` e WAV vazio.
- [ ] **Mic USB desplugado**: (a) id salvo de USB ausente cai no padrão com aviso; (b) desplugar **durante** `mic`/`meeting`:
  aparecem `[erro de stream]` e as tentativas de reabertura com backoff; replugar retoma; o WAV tem o tempo coberto, com zeros no buraco.
- [ ] Simular travamento de abertura (driver lento): a abertura falha em 5 s e uma nova é recusada enquanto a anterior não termina.
- [ ] Trocar a saída padrão durante `loopback`; saídas e mics em taxas diferentes (44,1/48/96 kHz, headset BT de 16 kHz).
- [ ] `meeting` de 30+ min: `lacunas`/`descartadas` por trilha devem ficar ~0 além dos buracos reais; sem deriva audível entre mic e sistema (bater palmas com som tocando no início e no fim); CPU.
- [ ] Trocar o microfone/saída padrão do Windows durante `mic` e `loopback`: aparece `padrão do Windows mudou` e a gravação segue no novo dispositivo.
- [ ] `loopback` com nada tocando: WAV com a duração pedida, tudo zero.
- [ ] Opus/HE-AAC: confirmar a mensagem de erro e decidir entre as opções de cobertura.

## Pendências da revisão final (Opus) para o porte

- Teste de integração do `Reader`/`FollowerSync` com o `StreamResampler` real, incluindo silêncio longo no loopback e reabertura no meio; documentar ou compensar o deslocamento constante de ~20–40 ms entre trilhas (latência interna do resampler).
- AGC por percentil (p99,9) com limitador suave em vez de teto pelo pico absoluto.
- `cache.refresh()` uma vez por evento de troca de dispositivo padrão, fora do laço de slots.
- `windows` sob `[target.'cfg(windows)'.dependencies]` e `mod notify` sob `#[cfg(windows)]`.
- Teste manual em hardware com o serviço de áudio saudável: reunião ≥ 1 h, troca de fone Bluetooth no meio e silêncio prolongado do sistema.
