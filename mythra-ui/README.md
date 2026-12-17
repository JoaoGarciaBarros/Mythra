# Mythra UI (`mythra-ui`)

Interface web responsiva (Mobile-First, Desktop-Ready) do agregador de mídia **Mythra**. Consome o backend Rust `mythra-core` em `http://127.0.0.1:8787` e entrega uma experiência única de vídeo e leitura: busca, catálogo inicial, “Continuar assistindo”, **“Continuar lendo”**, favoritos, detalhes, episódios, player HLS/MP4 com proxy local, **leitor de livros/mangás/manhwas** com modos paginado e cascata/Webtoon e a tela **Extensões** para instalar, ativar/desativar e remover plugins externos declarativos.

Feita com **Vite + React 19 + TypeScript estrito + Tailwind CSS 3.4**, usando apenas `lucide-react` (ícones) e `hls.js` (HLS) como bibliotecas de apoio. Sem roteador externo, sem framework de estado e sem fontes/CDNs externos — pensada para rodar no navegador e, futuramente, dentro do **Tauri v2** (Desktop e Android/APK).

## Requisitos

- Node.js `^20.19.0 || >=22.12.0` (validado com Node `26.15.0` / npm `11.21.3`) e npm.
- Backend `mythra-core` em execução (`cargo run --bin mythra_server` na pasta `../mythra-core`).

## Como rodar

Terminal 1 — backend:

```bash
cd ../mythra-core
cargo run --bin mythra_server
# Mythra Core Engine ouvindo em http://127.0.0.1:8787
```

Terminal 2 — frontend:

```bash
cd mythra-ui
npm install
npm run dev
# Vite em http://localhost:5173
```

Abra `http://localhost:5173` no navegador.

Variáveis de ambiente (opcionais):

| Variável | Padrão | Descrição |
|---|---|---|
| `VITE_API_URL` | `http://127.0.0.1:8787` | URL base do `mythra-core` no **modo Web standalone** (ignorada quando o app roda dentro do Tauri, que descobre a porta dinâmica via `invoke("get_backend_port")`) |

Para apontar para outro backend no modo Web, copie `.env.example` para `.env.local` e ajuste `VITE_API_URL`. Variáveis `VITE_*` são embutidas no bundle em tempo de build. No app Tauri (Desktop/Android), o backend é embutido no próprio processo e a UI resolve `http://127.0.0.1:{port}` em runtime, sem precisar definir `VITE_API_URL`.

Scripts:

| Comando | O que faz |
|---|---|
| `npm run dev` | Servidor Vite em `http://localhost:5173` (porta estrita) |
| `npm run typecheck` | `tsc --noEmit` com TypeScript estrito |
| `npm run build` | Typecheck + build de produção em `dist/` |
| `npm run preview` | Pré-visualização do build em `http://localhost:4173` |

## Estrutura

```text
mythra-ui/
├── package.json
├── index.html
├── tailwind.config.js
├── postcss.config.js
├── vite.config.ts
├── tsconfig.json
├── .env.example
├── public/
│   └── favicon.svg
└── src/
    ├── main.tsx
    ├── App.tsx                    # Roteamento hash, health check, flush antes de navegar
    ├── index.css                  # Tailwind, tema cinema, range do player, utilidades
    ├── vite-env.d.ts
    ├── types/
    │   └── mythra.ts              # Interfaces espelhando os modelos JSON do mythra-core
    ├── api/
    │   └── client.ts              # Cliente tipado + buildProxyUrl + memória de provedor
    ├── hooks/
    │   └── useDebouncedProgress.ts # POST /api/progress com debounce + maxWait + flush
    ├── lib/
    │   ├── cn.ts                  # Junção de classes condicionais
    │   ├── format.ts              # Rótulos, tempo, percentual, guards de tipo
    │   └── subtitles.ts           # Conversão SRT → WebVTT
    ├── components/
    │   ├── Navbar.tsx             # Topo fixo + navegação inferior mobile + status da API
    │   ├── MediaCard.tsx          # Card com pôster/fallback, badge, favorito e progresso
    │   ├── StatusPanel.tsx        # Estados vazios/erro compartilhados
    │   └── VideoPlayer.tsx        # Player hls.js/MP4, qualidade, legendas, atalhos
    └── pages/
        ├── Home.tsx               # Home (Continuar assistindo/lendo), busca e favoritos
        ├── Watch.tsx              # Detalhes, episódios, fontes e player integrado
        ├── Read.tsx               # Leitor: modos paginado/cascata, capítulos, EPUB, progresso
        └── Plugins.tsx            # Extensões: nativos somente leitura, instalar/toggle/remover plugins
```

## Rotas (hash routing)

O roteamento usa `window.location.hash` — funciona em qualquer hospedagem estática e em WebViews Tauri/Android sem fallback de servidor para `index.html`.

| Rota | Tela |
|---|---|
| `#/` | Home: hero com busca rápida, “Continuar assistindo”, “Continuar lendo” e catálogo inicial |
| `#/search?q=...&type=...` | Busca com filtro de tipo (`movie`, `series`, `anime`, `manga`, `manhwa`, `book`) |
| `#/favorites` | Favoritos persistidos no backend |
| `#/watch/{provider}/{mediaId}?unit={unitId}` | Detalhes + episódios + player (vídeo) |
| `#/read/{provider}/{mediaId}?unit={unitId}` | Leitor: capítulos, EPUB para download, modos paginado/cascata (livros, mangás, manhwas) |
| `#/plugins` | Extensões: provedores nativos (somente leitura) e plugins externos instalados; instalar por JSON/URL, ativar/desativar e remover |

`type` inválido na URL é ignorado (equivale a “Todos os tipos”). Rotas desconhecidas caem na Home.

**Navegação unificada:** clicar em um `MediaCard` de `Book`, `Manga` ou `Manhwa` (na busca, nos favoritos ou em “Continuar lendo”) abre `#/read/:provider/:id`; filmes, séries e animes continuam abrindo `#/watch/...`. A decisão fica centralizada em `App.handleOpenMedia` via `isReadingMediaType`. O backend de progresso não guarda `media_type`/`provider_id`; a Home resolve os detalhes de cada item de `/api/progress` e separa “Continuar assistindo” de “Continuar lendo” (com pista pelo id do provedor se os detalhes falharem).

## Arquitetura e decisões

### Cliente API e proxy (`src/api/client.ts`)

- **Descoberta dinâmica da base URL**: `resolveApiBaseUrl()` verifica `window.__TAURI_INTERNALS__`. Quando existe (app empacotado com Tauri v2, Desktop ou Android), chama `invoke("get_backend_port")` de `@tauri-apps/api/core`, valida a porta e memoriza `http://127.0.0.1:${port}` — o servidor Axum do `mythra-core` é embutido no processo do app e escuta em porta dinâmica (`127.0.0.1:0`, fallback `8787`). No navegador puro, usa `VITE_API_URL` (padrão `http://127.0.0.1:8787`), sem barra final. Se a invocação falhar, a promise é limpa para permitir nova tentativa.
- Funções tipadas: `checkHealth`, `searchMedia`, `getMediaDetails`, `getEpisodes`, `getStreams`, **`getChapters`**, **`getPages`**, `getContinueWatching`, `getProgressForMedia`, `saveProgress`, `toggleFavorite`, `getFavorites`, `saveFavorite`, `removeFavorite`, **`getPlugins`**, **`installPlugin`**, **`togglePlugin`**, **`deletePlugin`**.
- **Todas as requisições aguardam `resolveApiBaseUrl()`**: `request()` resolve a base antes de cada `fetch` e usa essa URL também na mensagem de erro de rede.
- Erros são normalizados em `ApiError` (`status`, `code`, `message`). Falha de rede vira uma mensagem clara com a URL do backend; o formato `{ "error": { "code", "message" } }` do `mythra-core` é respeitado.
- **`buildProxyUrl(source)` é assíncrono**: aceita qualquer objeto `{ url, headers? }` (`StreamSource`, página de imagem etc.), aguarda `resolveApiBaseUrl()` e devolve:
  `{baseUrl}/proxy?url=<encodeURIComponent(source.url)>&headers=<encodeURIComponent(JSON.stringify(source.headers ?? {}))}`.
  Todo stream, legenda externa e imagem de página remota passam por esse helper. `VideoPlayer` resolve a URL de mídia e de cada legenda com `await` antes de anexar ao `<video>`/`hls.js`/`fetch` (mostrando erro claro se a descoberta da porta falhar).
- **`resolvePageAsset(page)` é assíncrono**: classifica uma `PageSource` para o leitor aguardando `buildProxyUrl` quando necessário: `page.content` presente → `{ kind: "html", html }` usado diretamente; `image_url` `http(s)` → `{ kind: "image", src }` roteado por `/proxy` com `page.headers`; `data:` → imagem usada direto, ou `data:text/html`/`data:text/plain` decodificados para HTML/texto. O `Read` resolve todas as páginas do capítulo com `Promise.all` antes de renderizar.
- O backend de progresso guarda apenas `media_id`/`unit_id` (sem `provider_id`). Para abrir “Continuar assistindo/lendo” em itens cujo ID não começa com o provedor, a UI mantém um mapa local leve `media_id → provider_id` em `localStorage` (com fallback pelo prefixo do ID). O mapa é atualizado ao abrir um item e ao carregar detalhes.

### Player (`src/components/VideoPlayer.tsx`)

- **HLS**: se `format === "hls"` ou a URL termina em `.m3u8`, usa `hls.js` quando `Hls.isSupported()`, com fallback para HLS nativo via `video.canPlayType("application/vnd.apple.mpegurl")` (Safari/iOS WebView). Se nenhum for suportado, mostra erro explicativo sugerindo MP4.
- **MP4/MKV/diretos**: atribui `buildProxyUrl(source)` ao `<video>` (o proxy repassa `Range` e `206`, permitindo seek).
- **Troca de fonte/qualidade**: captura `currentTime` e se estava tocando, troca a fonte, faz seek ao tempo preservado no `loadedmetadata` e retoma com `play()`. Se a nova fonte for mais curta que o tempo atual, o seek é limitado à duração dela.
- **Retomada**: `initialTime` é aplicado no `loadedmetadata`, limitado à duração. Abrir a tela sem dar play **não** grava progresso (o `timeupdate` do seek inicial é ignorado até o primeiro `play`).
- **Legendas**: faixas de `StreamSource.subtitles` são baixadas via `/proxy` com os headers da fonte. Conteúdo que já começa com `WEBVTT` é usado como está; `.srt` é convertido para WebVTT em memória (`srtToVtt`) e servido por Blob URL em `<track kind="subtitles">`. O seletor mostra “Nenhuma” quando a fonte não traz legendas, “(carregando…)” enquanto baixa e “(indisponível)” em falha.
- **Erros**: overlay claro com “Tentar novamente” e botões “Usar {qualidade} · {formato}” para as demais fontes. Falhas fatais de HLS, erros nativos de mídia e rejeição de `play()` são tratados.
- **Controles**: play/pause, ±10 s, mudo/volume, barra de seek, tempo atual/total, seletor de fonte/qualidade, seletor de legendas e tela cheia (`requestFullscreen` no contêiner, com fallback `webkitEnterFullscreen` em iOS).
- **Atalhos** (com o player focado): `Espaço`/`K` play/pause, `←`/`→` ±10 s, `M` mudo, `F` tela cheia, `C` alterna legendas.
- **Deck de controles fora da imagem**: no mobile os controles ficam abaixo do vídeo em duas linhas compactas, com alvos de toque de 40 px; no desktop ficam em uma linha. Em tela cheia o deck acompanha o contêiner.
- Para trocar de episódio, o `Watch` remonta o player com `key={selectedUnitId}`, reiniciando fonte, tempo e legendas.

### Leitor (`src/pages/Read.tsx`)

- **Dois modos alternáveis na barra superior** (sticky abaixo do header fixo): `Paginado` e `Cascata`.
  - **Paginado**: exibe uma página por vez; navegação por clique nas bordas esquerda/direita (faixas de 18% no mobile / 13% no desktop), botões Anterior/Próximo e setas do teclado `←`/`→` (ignoradas quando o foco está em inputs/selects/editáveis). Para páginas HTML/texto há controle de fonte `A−`/`A+` (15–29 px, persistido em `localStorage`).
  - **Cascata/Webtoon**: renderiza todas as páginas em uma coluna `max-w-3xl mx-auto` (768 px), com imagens `loading="lazy"`; um `IntersectionObserver` com faixa central (`rootMargin: -42%`) identifica a página visível, atualiza o contador e o progresso. O observer só é armado após um scroll real do usuário, evitando que o posicionamento inicial (retomada/troca de modo) altere a página; ao voltar de Cascata para Paginado, a página atual é preservada e a rolagem retorna ao topo.
- **Conteúdo**: renderiza `page.content` como HTML sanitizado pelo backend em `.reader-prose` (tipografia serifada, títulos, citações, listas, tabelas, imagens responsivas) ou páginas de imagem via `resolvePageAsset`. Cliques em links dentro do texto nunca mudam o hash da SPA; links `http(s)` abrem em nova aba.
- **Capítulos e formatos**: lista de capítulos selecionáveis e links de download direto (`download_url`, somente `http/https`) em painel lateral `lg+` e em um `<details>` no mobile; unidades EPUB aparecem como “Baixar EPUB” e não são carregadas como páginas. Em obras somente download, o leitor mostra um painel com os links.
- **Retomada e progresso**: salva `(página_atual 1-based, total_de_paginas)` via `useDebouncedProgress` apenas quando o usuário muda de página (clique, teclado ou scroll do observer) — abrir/retomar não regrava nada. Ao carregar as páginas, restaura exatamente a página salva do capítulo (limitada ao total) e, no modo cascata, rola até ela. Ao trocar de capítulo ou voltar, aguarda `flush()`; o `App` aguarda o flush registrado antes de desmontar a rota.
- **Provedores somente de metadados**: se `/api/chapters` falhar com “não está registrado” (ex.: `anilist`), a tela mostra os detalhes da obra e explica que o provedor contribui apenas com metadados.
- **Mobile**: barra do leitor compacta em uma linha (`Paginado | Cascata | 9/133 | A− A+`), sumário de capítulos colapsável, sem overflow horizontal em 360 px.

### Extensões (`src/pages/Plugins.tsx`)

- **Provedores nativos somente leitura**: lista fixa `cinemeta`, `demo`, `openlibrary` e `anilist` com badges de capacidade (Metadados/Vídeo/Leitura) e selo “Nativo” bloqueado — não podem ser desativados nem removidos pela UI.
- **Extensões externas**: carrega `GET /api/plugins` e mostra cada plugin com nome, versão, `id`, autor, descrição, badges de capacidade, estado (Ativa/Desativada) e contagem “instaladas · ativas”. O estado vazio orienta a instalar um manifesto; erros de carregamento exibem botão “Tentar novamente”.
- **Ativar/desativar**: switch acessível (`role="switch"`, `aria-checked`) chama `PATCH /api/plugins/{id}` e reflete imediatamente o estado retornado, com bloqueio do controle durante a requisição e banner de feedback. O backend registra/desregistra o provedor em runtime.
- **Remover**: confirmação em dois passos no próprio cartão (“Remover” → “Remover definitivamente”), explicando que o arquivo `{id}.json` será apagado e o provedor desregistrado; chama `DELETE /api/plugins/{id}`, remove o cartão da lista e mostra o estado vazio quando era o último.
- **Catálogo rápido no modal de instalação**: quatro botões de instalação em 1 clique (`Filmes & Séries BR`, `Filmes & Séries EN`, `Mangá & Manhwa`, `Livros & HQs`) enviam os manifestos oficiais de `mythra-core/plugins-catalog/` via `POST /api/plugins` com `{ manifest }`, sem sair do modal; o envio fecha o modal, adiciona o cartão e mostra o banner de sucesso.
- **Modal "Instalar extensão"**: acessível (`role="dialog"`, `aria-modal`, foco inicial no campo, fechamento por Escape ou clique no backdrop bloqueado durante o envio), com o catálogo rápido acima e duas abas para instalação personalizada:
  - **Colar JSON**: textarea com validação local de sintaxe/objeto antes do envio e botões “Usar exemplo (Open Library)” (preenche o manifesto de exemplo) e “Limpar”. O envio faz `POST /api/plugins` com `{ "manifest": <objeto> }`.
  - **URL remota**: campo `type="url"` com validação local de protocolo `http/https` e envio `{ "url": "..." }`; o backend baixa e valida o manifesto.
  - Erros do backend (`ApiError`, ex.: campo ausente, ID reservado, duplicado, 404 remoto) e falhas locais aparecem em um alerta `role="alert"` dentro do modal; o sucesso fecha o modal, insere/atualiza o cartão e exibe banner informando que o provedor já está em `/api/providers`.
- **Feedback e estado**: banners de sucesso/erro com `role="status"`/`role="alert"` e auto-dispensa em 6 s após mutações; o cartão recém-instalado entra ordenado por `id` sem recarregar a página. Toda a tela é carregada sob demanda (`React.lazy`) no chunk próprio.

### Progresso (`src/hooks/useDebouncedProgress.ts`)

- Cada atualização enfileira um payload (`media_id`, `unit_id`, `progress_seconds_or_page`, `total`): no player, `(currentTime, duration)`; no leitor, `(página_atual, total_de_páginas)`.
- **Debounce + maxWait**: o envio ocorre 1,2 s após a última atualização; durante uso contínuo, um `maxWait` de 5 s garante um save pelo menos a cada ~5 s (sem isso, `timeupdate`/mudanças frequentes resetariam o debounce para sempre).
- Envios são serializados: um `flush()` concorrente aguarda o POST em voo e depois persiste a atualização mais nova.
- `pagehide`, `visibilitychange` (oculto) e unmount disparam `flush()` com `fetch(..., { keepalive: true })`.
- **Sem corrida com a Home**: `Watch` e `Read` registram seu `flush` no `App`; o listener de `hashchange` aguarda esse flush antes de trocar a rota e desmontar a tela. Assim a Home só monta depois que o POST mais recente foi concluído e o GET `/api/progress` já lê o progresso atualizado — inclusive ao clicar em “Início”, usar o botão “Voltar” ou o histórico do navegador.
- Ao trocar de episódio ou capítulo, a tela também aguarda `flush()` antes de buscar a nova unidade.
- A UI mostra “Salvando progresso…”, “Progresso salvo às HH:MM” ou a mensagem de erro; um erro mantém o payload pendente para a próxima tentativa.

### Responsividade e preparo para Tauri/APK

- Header fixo com marca e indicador de `/api/health` (online/offline/verificando, com polling de 20 s, ao voltar a visibilidade e em eventos `online`/`offline`).
- Navegação inferior fixa no mobile (`< md`) com quatro destinos (Início, Buscar, Favoritos, Extensões), alvos de toque de 64 px e largura mínima de 72 px por item; pills no topo em desktop.
- Grid de catálogo: 2 colunas em 360 px, 3 em `sm`, 4 em `md`, 5 em `lg`, 6 em `2xl`, dentro de largura máxima de 1600 px para telas ultrawide.
- Layout do `Watch` em CSS Grid: no mobile a ordem é player → episódios → detalhes; em `lg+` o player e os detalhes ficam na coluna principal e episódios na lateral. No `Read`, a barra de modos é sticky sob o header, o sumário de capítulos fica em `<details>` no mobile e em sidebar sticky (`lg+`, com painel de informações da obra).
- Sem dependência de APIs exclusivas de Node no runtime; `localStorage` e fullscreen são acessados com fallback/`try-catch`; roteamento por hash e assets locais (sem CDN de fontes). `body { overflow-x: clip }` preserva `position: sticky` sem barra horizontal.
- `Watch` (+ `VideoPlayer`/`hls.js`), `Read` e `Plugins` são carregados sob demanda com `React.lazy`: a Home inicial fica em ~268 kB min / ~84 kB gzip; o chunk do leitor tem ~27 kB min / ~7,8 kB gzip, o de Extensões ~26 kB min / ~7,2 kB gzip e o do player ~615 kB min / ~190 kB gzip, baixados somente ao abrir a tela correspondente.
- Empacotado no shell Tauri v2 do monorepo (`../src-tauri`): `vite.config.ts` define `base: "./"` para os assets do bundle (`dist/index.html` referencia `./assets/...` e `./favicon.svg`), funcionando na WebView de Desktop e Android. A UI detecta `window.__TAURI_INTERNALS__`, descobre a porta do servidor Axum embutido com `invoke("get_backend_port")` e usa `http://127.0.0.1:{port}` para API, proxy HLS e imagens; o modo Web standalone continua usando `VITE_API_URL`/`http://127.0.0.1:8787`. A CSP do Tauri permite `blob:`, `data:` e `http://127.0.0.1:*` em mídia/imagens/conexões. Em produção, restrinja CORS/Origins e proteja o proxy local.

## Integração com o backend

| Ação na UI | Requisição |
|---|---|
| Status da API | `GET /api/health` |
| Busca / sugestões / catálogo inicial | `GET /api/search?q=...&type=...` |
| Detalhes no `Watch` | `GET /api/details/{provider}/{id}` |
| Episódios/filme | `GET /api/episodes/{provider}/{media_id}` |
| Fontes de vídeo | `GET /api/streams/{provider}/{episode_id}` |
| Capítulos e formatos de leitura | `GET /api/chapters/{provider}/{media_id}` |
| Páginas de leitura | `GET /api/pages/{provider}/{chapter_id}` |
| “Continuar assistindo” + “Continuar lendo” | `GET /api/progress` |
| Progresso por mídia | `GET /api/progress?media_id=...` |
| Salvar progresso | `POST /api/progress` |
| Favoritos | `GET/POST /api/favorites`, `DELETE /api/favorites/{media_id}` |
| Extensões instaladas | `GET /api/plugins` |
| Instalar extensão (JSON inline ou URL) | `POST /api/plugins` com `{ "manifest": {...} }` ou `{ "url": "..." }` |
| Ativar/desativar extensão | `PATCH /api/plugins/{id}` com `{ "enabled": bool }` |
| Remover extensão | `DELETE /api/plugins/{id}` |
| Mídia e legendas | `GET /proxy?url=...&headers=...` |

O catálogo inicial da Home consulta `bunny`, `tears` e `sintel` (tipo `movie`), exibindo Big Buck Bunny, Tears of Steel e Sintel (Trailer) no provedor demo — e qualquer outro resultado que os provedores ativos retornarem. Erros de provedores individuais são absorvidos pelo registro do backend; se a API estiver offline, as seções mostram erro com botão de tentar novamente e o indicador no topo fica “API offline”.

## O que foi validado no navegador

Validação real com o backend `mythra_server` (`127.0.0.1:8787`) e Vite (`localhost:5173`), usando banco SQLite temporário:

- **Typecheck e build**: `npm run typecheck` e `npm run build` sem erros; `typecheck` incluso no build. Após adicionar `base: "./"`, o `dist/index.html` gerado passou a usar `./assets/...` e `./favicon.svg`.
- **Tauri v2 — porta dinâmica simulada**: com o build de produção servido por `vite preview` (`localhost:4173`) e um `window.__TAURI_INTERNALS__.invoke` injetado retornando a porta dinâmica `50872` do servidor embutido real, a UI chamou `get_backend_port` uma única vez e dirigiu todas as requisições a `http://127.0.0.1:50872` (health, busca, progresso, detalhes e proxy). O player HLS do Big Buck Bunny anexou MSE (`blob:...`), com duração `10:34`, `readyState 4` e master playlist, sub-playlist e segmento `.ts` passando pelo `/proxy` na porta dinâmica; o leitor abriu `#/read/openlibrary/openlibrary%3A84?unit=openlibrary%3A84%3Ahtml` e renderizou o texto do Frankenstein (2942 caracteres) com as páginas resolvidas de forma assíncrona.
- **Web standalone (build de produção)**: com `mythra_server` real em `127.0.0.1:8787` e `vite preview` em `localhost:4173`, sem `__TAURI_INTERNALS__`, a UI usou `http://127.0.0.1:8787`, exibiu “API online”, carregou a Home e não registrou erros de console — confirmando que o modo web não foi afetado pelo empacotamento Tauri.
- **Health check**: indicador “API online” e versão `0.1.0` via `/api/health`.
- **Busca e navegação**: busca digitada “bunny” → `#/search?q=bunny` → 1 resultado (Big Buck Bunny) → card abre `#/watch/demo/demo%3Abig-buck-bunny`; chunk lazy do Watch carregado corretamente.
- **HLS via proxy**: `hls.js` anexou MSE (`video.currentSrc = blob:...`), duração `10:34`, `readyState 4`, `currentTime` avançando; o console não teve erros de CORS e as requisições de rede mostraram master playlist, sub-playlist e segmentos `.ts` passando por `/proxy`.
- **Troca HLS → MP4**: com o HLS em `7,27 s` e tocando, a seleção de “Trailer · MP4” carregou `.../proxy?url=...bunny/trailer.mp4` e retomou em `9,35 s`, `paused=false`, duração `0:33`, sem erros.
- **Progresso automático e “Continuar assistindo”**: o backend recebeu POSTs durante a reprodução; ao clicar em “Início”, o card apareceu em “Continuar assistindo” com percentual e barra (88% no teste final, salvo antes de o trailer terminar). Após **reload** da página, o card e o percentual continuaram presentes.
- **Retomada**: abrir o card de “Continuar assistindo” navegou para `...?unit=demo%3Abig-buck-bunny%3Amovie`, exibiu “Retomado de 0:21” e o vídeo ficou em `currentTime = 21.565 s` ao carregar.
- **Sem save indevido ao abrir**: com o progresso apagado, abrir o Watch e permanecer pausado por quase 3 s manteve `GET /api/progress` com 0 itens e a mensagem “O progresso é salvo automaticamente durante a reprodução.”.
- **Favoritos**: coração adiciona via `POST /api/favorites`, atualiza `aria-pressed`, toast de confirmação, aparece em `#/favorites` e persiste após reload.
- **Legendas**: com um servidor local temporário (removido depois) fornecendo um `.srt` e um `.vtt` e um patch de teste injetando `subtitles` na resposta de streams, o seletor habilitou “Português (SRT)” e “English (VTT)”; o SRT foi convertido para WebVTT e ambos os `<track>` carregaram cues corretamente (`mode="showing"`). O `DemoVideoProvider` original não traz legendas, então no uso normal o seletor mostra “Nenhuma”.
- **Atalhos**: com o player focado, `Espaço` iniciou/pausou, `→` avançou ~10 s, `M` alternou mudo (`muted=true` e rótulo “Ativar som”). O botão de tela cheia chamou `requestFullscreen` no contêiner `.player-shell` (o atalho `F` usa a mesma função).
- **Mobile 360 px**: renderizado em um iframe de 360 px de largura; Home, Watch e Read sem overflow horizontal (`scrollWidth` dentro da viewport), navegação inferior ativa com quatro alvos de 64 px, formulário empilhado, player com deck compacto em duas linhas, barra do leitor em uma linha e sumário de capítulos colapsável.
- **Leitura ponta a ponta (Open Library real)**: a partir do CTA “Testar com ‘frankenstein’” da Home, a busca `#/search?q=frankenstein&type=book` retornou 8 livros; o card de “Frankenstein; or, The modern Prometheus” abriu `#/read/openlibrary/openlibrary%3A84` (e não `/watch`). O leitor carregou 133 páginas sanitizadas, com capítulos “Texto completo” e link “Baixar EPUB” (`https://www.gutenberg.org/ebooks/84.epub3.images`) e sem tags `<script>`/`<iframe>`/`<style>` no conteúdo.
- **Paginação e fonte**: `→` avançou das páginas 1 → 2 → 3 com troca real do texto exibido; o botão de borda “Próxima página” avançou para a 4; `A+`/`A−` alteraram a fonte computada de 19 px → 21 px → 19 px → 17 px → 19 px.
- **Cascata + IntersectionObserver**: a troca para “Cascata” renderizou as 133 páginas em coluna de 768 px (`max-w-3xl mx-auto`), posicionou a página 4 no topo e manteve a barra sticky em `top: 64 px`. Rolar até a página 8 atualizou o contador para “Página 8 de 133” e salvou `8/133` no backend; voltar para “Paginado” preservou o texto e a página 8.
- **“Continuar lendo” e retomada**: ao clicar em “Início”, a Home exibiu a seção “Continuar lendo” com “1 na estante”, capa real do Gutenberg, “Frankenstein; or, The modern Prometheus” e **6%** (8/133), enquanto “Continuar assistindo” permaneceu vazio. Após reload, o card persistiu. Clicar no card abriu `#/read/openlibrary/openlibrary%3A84?unit=openlibrary%3A84%3Ahtml` e retomou exatamente na **página 8 de 133** com o mesmo trecho. Avançar para a página 9, aguardar o save e recarregar diretamente o leitor também retomou na **página 9 de 133**; o backend confirmou `progress_seconds_or_page: 9, total: 133, unit_id: "openlibrary:84:html"`, e a Home passou a mostrar **7%**. Abrir/retomar não regravou o progresso sozinho.
- **Extensões — carregamento e estado vazio**: abrir `#/plugins` mostrou o link “Extensões” ativo (desktop e mobile), os quatro provedores nativos somente leitura (`cinemeta`, `demo`, `openlibrary`, `anilist`) com seus badges e o estado vazio “Nenhuma extensão externa instalada” quando `GET /api/plugins` retornou `{ "plugins": [] }`.
- **Extensões — instalação por JSON**: no modal “Instalar extensão”, colar um JSON inválido e enviar mostrou “JSON inválido: Expected double-quoted property name in JSON at position 20...” no alerta do modal sem fechá-lo; “Usar exemplo (Open Library)” preencheu o manifesto `sample-openlibrary` (1178 caracteres) e limpou o erro; o envio instalou via `POST /api/plugins`, fechou o modal, exibiu o banner “Extensão ‘Open Library Alternativo (Exemplo)’ instalada e ativa...” e o cartão com v1.0.0, badge METADADOS e switch ativo. Em seguida `GET /api/plugins` retornou o plugin habilitado, `GET /api/providers` passou a listar `sample-openlibrary` em `metadata` e o arquivo `sample-openlibrary.json` foi salvo no diretório de plugins.
- **Extensões — busca retorna itens do plugin**: com o plugin ativo, `GET /api/search?q=alice&type=book` retornou 64 itens — 32 do Open Library nativo e 32 do `sample-openlibrary` (ex.: “Alice's Adventures in Wonderland”, `id: "11"`, `poster_url: "https://www.gutenberg.org/cache/epub/11/pg11.cover.medium.jpg"`, `media_type: "book"`, `external_ids.openlibrary: "11"`).
- **Extensões — ativar/desativar**: clicar no switch chamou `PATCH /api/plugins/sample-openlibrary` com `{ "enabled": false }`, o cartão passou a “Desativada”, `.state.json` persistiu `disabled: ["sample-openlibrary"]` e `sample-openlibrary` saiu de `/api/providers`; clicar novamente reativou o plugin e o provedor voltou a ser listado. A persistência após reload é coberta pelo teste de unidade do `PluginManager`.
- **Extensões — remoção**: “Remover” abriu a confirmação em dois passos; “Remover definitivamente” chamou `DELETE /api/plugins/sample-openlibrary`, exibiu o banner de remoção, voltou ao estado vazio, apagou `sample-openlibrary.json`, manteve apenas `.state.json` com `disabled: []` e removeu o provedor de `/api/providers` e `/api/plugins` (restando apenas `anilist`, `cinemeta`, `openlibrary` em metadados, `demo` em vídeo e `openlibrary` em leitura).
- **Extensões — instalação por URL remota**: a aba “URL remota” rejeitou localmente `ftp://example.com/plugin.json` com “A URL deve começar com http:// ou https://.” e instalou o plugin a partir de `http://127.0.0.1:8799/sample_plugin.json` servido por um servidor HTTP local temporário, com o cartão e o provedor aparecendo em `/api/providers`; em seguida o plugin foi removido pela própria UI.
- **Extensões — mobile 360 px**: a página foi medida em um iframe de 360 px de largura: sem overflow horizontal (`clientWidth` e `scrollWidth` iguais a 348 px), quatro itens de 83 px na barra inferior com “Extensões” ativo, navegação desktop oculta e modal de instalação ocupando a largura da viewport (textarea de 324 px, sem overflow interno).
- **Console**: apenas o aviso informativo do React DevTools em desenvolvimento nos fluxos prévios; nenhum erro de console foi registrado nos fluxos finais de vídeo, leitura e extensões.

### Observações e limites conhecidos

- **Tela cheia no ambiente de teste**: o botão/atalho chamou `requestFullscreen` no `.player-shell`, mas o navegador embutido usado na validação manteve a promise pendente e não entrou em fullscreen nativo. O caminho de código está coberto; confirme visualmente em um navegador comum ou no APK.
- **DemoVideo mistura filme completo e trailer**: o HLS do Big Buck Bunny tem ~10:34, mas a fonte MP4 é um trailer de 33 s. Trocar para “Trailer · MP4” depois de 0:33 faz o seek ser limitado ao fim do trailer e o progresso vai a 100% (o item sai de “Continuar assistindo” por estar concluído). Para testar a troca preservando o tempo, troque antes de 0:33. Em provedores reais, as fontes representam o mesmo conteúdo.
- **Itens só de metadados**: resultados do Cinemeta não têm `VideoProvider` associado no backend atual; o Watch exibe os detalhes e uma mensagem clara de que o provedor não oferece vídeo, em vez de quebrar. O mesmo vale para resultados de mangá/novel do AniList no Read: o AniList fornece apenas metadados, então a tela explica que é necessário um `ReadingProvider` para obter páginas.
- **AniList ao vivo neste ambiente**: o handshake `rustls` do `mythra-core` contra `graphql.anilist.co` falhou com `TLS handshake eof` durante a validação (requisições via curl/schannel funcionavam). O backend foi validado com servidor GraphQL mock; a UI de leitura foi validada com o Open Library real.
- **Mangás/manhwas**: o leitor já suporta páginas em imagem (`resolvePageAsset` → `/proxy` → `<img>`, modo paginado e cascata/Webtoon com `IntersectionObserver`), mas ainda não há um `ReadingProvider` de mangá registrado no backend (o Open Library cobre livros e o AniList só metadados). O EPUB do Open Library é oferecido como download direto, não como leitura paginada interna.
- **Plugins externos e rede**: manifestos são interpretados pelo backend, que faz as requisições HTTP declaradas e injeta os headers padrão (inclusive nos streams/páginas entregues ao `/proxy`). O `sample-openlibrary` é somente de metadados e consulta o Open Library real: no teste E2E a busca ao vivo retornou 32 itens do plugin, mas uma chamada de detalhes sofreu timeout de rede pontual neste ambiente (a mesma URL também falhou em requisição direta fora do Mythra); o mapeamento de detalhes do runtime é coberto por servidor mock nos testes do `mythra-core`. Instale apenas manifestos de fontes confiáveis.
- **Produção/Tauri**: o proxy do backend é aberto e o CORS é permissivo para desenvolvimento local. Antes de expor o app, restrinja origens e proteja o proxy. O `README.md` do `mythra-core` detalha essas recomendações.
