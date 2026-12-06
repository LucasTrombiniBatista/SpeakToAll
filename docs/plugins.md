# Plugins

Plugins estendem o SpeakToAll sem mexer no código do app. O modelo segue o do Obsidian: cada plugin é uma pasta com um manifest e um `main.js`, recebe uma API controlada e tudo que ele registra é desfeito ao ser desativado. A loja é só um índice JSON que aponta para as releases do GitHub de cada autor.

> **API 2 (app Tauri).** O código do plugin roda numa janela oculta do app (um webview), não mais no Node. Plugins da API 1, que usam `require('fs')` ou outros módulos do Node, não carregam mais: veja o [guia de migração](#migrar-da-api-1-para-a-api-2).

## Onde ficam

| Caminho (`%APPDATA%\speaktoall\`) | Conteúdo |
|---|---|
| `plugins/<id>/manifest.json` | Metadados |
| `plugins/<id>/main.js` | Código (CommonJS simples, roda no webview oculto) |
| `plugin-data/<id>.json` | Dados do plugin (`loadData`/`saveData`); sobrevive a atualizações |
| `plugins-catalog.json` | Último catálogo baixado (cache offline e kill switch) |

## Manifest

```json
{
  "id": "maiuscula-inicial",
  "name": "Maiúscula inicial",
  "version": "2.0.0",
  "apiVersion": 2,
  "minAppVersion": "0.1.12",
  "author": "SpeakToAll",
  "description": "Começa cada frase ditada com letra maiúscula.",
  "permissions": ["text"]
}
```

- `id`: minúsculas, números e `-`, e precisa ser igual ao nome da pasta.
- `apiVersion`: **obrigatório e igual a `2`**. Sem ele (ou com outro valor) o plugin aparece na aba Instalados como "precisa de atualização" e não pode ser ativado.
- `minAppVersion`: plugins que pedem uma versão mais nova que a do app são recusados.
- `permissions`: são só informativas por enquanto, exibidas antes de instalar. Valores sugeridos: `text`, `notes`, `network`.

## Código

```js
module.exports = ({ Plugin }) => class MeuPlugin extends Plugin {
  async onload() {
    this.addTextProcessor((text, { source, language }) => text.replace(/\bjava script\b/gi, 'JavaScript'));
    this.addCommand({ id: 'ola', name: 'Dizer olá', run: () => this.notify('Olá!') });
    this.registerEvent('note:created', (note) => console.log('nova nota', note.id));
  }
  onunload() {}
};
```

O host injeta a classe base pela factory. O `main.js` é avaliado como um módulo CommonJS mínimo (`module`, `exports`), sem `require` de nada: não existem `fs`, `path`, `child_process` nem outros módulos do Node. Chamar `require(...)` lança um erro que explica isso, o plugin aparece com a mensagem e o app segue funcionando. O que existe é o que um navegador tem: `fetch`, `setTimeout`, `setInterval`, `Promise`, `TextEncoder`, `console`...

### API da classe `Plugin`

| Método | O que faz |
|---|---|
| `addTextProcessor(fn)` | `fn(text, {source, language})` → texto (sync ou async). Roda no ditado antes de inserir o texto. Os processadores são encadeados na ordem dos ids dos plugins. **Prazo de 2 s por plugin**: se o plugin não responder a tempo, o texto segue sem a alteração dele |
| `addCommand({id, name, run})` | Botão na aba Plugins e item no submenu "Plugins" da bandeja |
| `registerEvent(name, fn)` | `dictation:state` `{state}` · `dictation:text` `{text, language}` · `note:created` (nota) · `settings:changed` (configurações seguras) |
| `registerInterval(fn, ms)` | `setInterval` limpo automaticamente |
| `loadData()` / `saveData(obj)` | JSON isolado por plugin (`Promise`) |
| `notify(msg)` | Toast na janela principal |

### `this.app`

`version`, `notes.{list, get, create, update}` e `getSettings()`. **Todos devolvem `Promise`** (na API 1 eram síncronos): use `await`. `getSettings()` devolve só `uiLanguage`, `language`, `injectMode`, `theme`, `hotkey` e `hotkeyMode`. A API só cresce: remover algo quebra plugins publicados.

## Ciclo de vida e falhas

- Na inicialização, o app lê `plugins/*`, valida os manifests e carrega os que estão em `enabledPlugins` (em `settings.json`). A janela oculta só é criada se houver plugin para carregar.
- Se o `onload` lançar um erro, o plugin é descarregado e o erro aparece na aba Instalados. O app continua funcionando.
- Erros em processadores, eventos e comandos são registrados no plugin, e o texto segue sem alteração.
- Ao desativar o plugin (ou ao sair do app), o `onunload` roda e depois tudo que foi registrado é desfeito.
- **Plugin que trava a janela** (por exemplo, um `for (;;) {}` num processador): o prazo estoura, o app percebe que a janela oculta não responde, a recria e deixa esse plugin de fora ("travou a janela dos plugins"). Os outros plugins recarregam sozinhos e o ditado não fica preso. O plugin só volta quando for ativado de novo ou atualizado.
- **Modo restrito** (`restrictedMode`): nenhum plugin é carregado.

## Loja

O catálogo fica em `pluginCatalogUrl`, por padrão `https://raw.githubusercontent.com/LucasTrombiniBatista/SpeakToAll/main/plugins.json`:

```json
{
  "plugins": [
    {
      "id": "maiuscula-inicial",
      "name": "Maiúscula inicial",
      "author": "SpeakToAll",
      "description": "…",
      "repo": "autor/repositorio",
      "category": "Texto",
      "permissions": ["text"]
    }
  ],
  "blocked": []
}
```

- O catálogo só é baixado quando a aba Loja é aberta. Sem rede, a loja usa o cache.
- **Instalar**: o app lê `GET /repos/<repo>/releases/latest` e baixa `manifest.json` e `main.js` (assets da release) para `plugins/<id>.tmp`. Se a release trouxer, em vez disso, um `<id>.zip` (ou `plugin.zip`) com os dois arquivos na raiz, o zip é extraído: só esses dois nomes são lidos, qualquer caminho suspeito (`..`, caminho absoluto, letra de unidade, `:`, barra invertida, link simbólico) recusa o zip inteiro, e há limite de tamanho (5 MB por arquivo). Depois o app valida (o `id` precisa conferir com o do catálogo, o `minAppVersion` precisa ser compatível e o `apiVersion` precisa ser `2`) e só então substitui a pasta. O plugin entra desativado.
- **Atualizações**: compara a `version` do manifest instalado com a da última release. Releases incompatíveis (app mais antigo que o `minAppVersion`, ou plugin da API 1) aparecem bloqueadas.
- **Kill switch**: os ids em `blocked` são descarregados e não carregam mais. Na inicialização, vale o `blocked` do último catálogo salvo, sem acessar a rede.

### Publicar um plugin

1. Crie uma release no GitHub com `manifest.json` e `main.js` como assets (`apiVersion: 2` no manifest).
2. Abra um PR no repositório do catálogo adicionando a entrada.
3. Depois da revisão e do merge, o plugin aparece na Loja.

## Segurança

O código roda numa janela do app, separada da interface, com uma capability própria: ela só enxerga os comandos da API de plugins (`plugin_*`: dados do próprio plugin, notas, configurações seguras, aviso) e **não escuta nenhum evento** do app, então não vê configurações como a chave da IA nem chama os comandos da interface. Isso é mais restrito que a API 1 (que tinha o acesso total do Node), e cada plugin roda no **próprio `<iframe sandbox="allow-scripts">`** (origem opaca, sem `__TAURI__`): ele não enxerga a página host nem outros plugins e só fala com o app por `postMessage`; quem chama o IPC é a página host, sempre com o id do iframe de origem. A janela também não navega para outro endereço nem abre janelas. Isso **não é uma sandbox de rede**: um plugin pode usar `fetch` para qualquer endereço, e como a origem do iframe é opaca (`Origin: null`), servidores sem CORS aberto (`Access-Control-Allow-Origin: *`) respondem ao navegador mas ele não entrega a resposta ao plugin; APIs públicas típicas (com CORS aberto) funcionam. O `processText` das importações e reuniões também passa pelos plugins, como no Electron; uma cadeia de plugins tem no máximo 3 s (2 s por plugin). As defesas continuam sendo a revisão do catálogo, o aviso de permissões antes de instalar, o kill switch e o Modo restrito. Os textos vindos de manifests e do catálogo são renderizados com `textContent`.

## Exemplo

`examples/plugins/maiuscula-inicial/`: copie a pasta para `%APPDATA%\speaktoall\plugins\` e ative o plugin na aba Plugins.

## Migrar da API 1 para a API 2

O Tauri não tem Node, então os plugins deixaram de rodar no processo main. O que muda:

1. **Manifest**: acrescente `"apiVersion": 2`. Se o plugin usa a API nova do app, suba também o `minAppVersion` para `0.1.12` ou mais.
2. **Nada de módulos do Node**: remova `require('fs')`, `require('path')`, `require('os')`, `child_process` etc.
   - arquivos do plugin: use `loadData()`/`saveData(obj)` (JSON isolado em `plugin-data/<id>.json`);
   - rede: use `fetch` (já existe no webview);
   - caminhos, datas e texto: `URL`, `Date`, `Intl`, `TextEncoder`... da própria linguagem.
3. **`this.app` é assíncrono**: `notes.list/get/create/update` e `getSettings()` devolvem `Promise`. Troque `const s = this.app.getSettings()` por `const s = await this.app.getSettings()`.
4. **Prazo no processador de texto**: cada plugin tem 2 s para devolver o texto no ditado. Trabalho demorado (rede lenta) deve sair do processador ou ser feito com cuidado.
5. **Sem acesso ao processo do app**: `process`, `Buffer` e `global` do Node não existem. `window`/`document` existem, mas a janela é oculta e não deve ser usada como interface.
6. **O restante é igual**: a factory `({ Plugin }) => class extends Plugin`, `onload`/`onunload`, `addCommand`, `addTextProcessor`, `registerEvent`, `registerInterval`, `notify`, e os mesmos eventos.

Plugins da API 1 já instalados continuam na pasta e aparecem na aba Instalados como "precisa de atualização"; basta o autor publicar uma versão com `apiVersion: 2` e usar **Atualizar** na aba Atualizações. Um plugin que declara `apiVersion: 2` mas ainda chama `require` falha no carregamento com uma mensagem clara, sem derrubar nada.

O app Electron (versões até a 0.1.12) continua com a API 1; um plugin pode ser publicado com `apiVersion: 2` e, se não usar nada do Node, funciona nos dois.

## Próximos passos

- Repositório do catálogo com uma GitHub Action que valide os PRs (manifest válido, id único e igual ao do catálogo, release com os arquivos).
- Checksums dos arquivos no catálogo.
- `styles.css` e pontos de extensão de interface.
- Permissões por plugin aplicadas de verdade (hoje o isolamento é de contexto, não de rede).
