# Mythra

Agregador de mídia **local-first** para vídeo (filmes, séries, animes) e leitura (mangás, manhwas e livros), com backend em Rust (`mythra-core`), interface React (`mythra-ui`) e empacotamento **Tauri v2** para Desktop (Windows/Linux) e Android (APK).

O monorepo contém:

```text
mythra/
├── mythra-core/          # Núcleo Rust: modelos, provedores, plugins, SQLite, proxy HLS e API Axum
├── mythra-ui/            # Frontend React 19 + TypeScript + Vite + Tailwind
└── src-tauri/            # Shell Tauri v2 (Desktop + Android) que embute o servidor do mythra-core
```

No modo empacotado, o Tauri inicia o servidor Axum **dentro do próprio processo Rust do app** em uma porta local dinâmica (`127.0.0.1:0`, com fallback para `8787`). A WebView descobre a URL base pelo comando `get_api_base_url` (com retry no boot frio do Android e diagnóstico completo por `get_backend_status`) e passa a usar `http://127.0.0.1:{port}` para API, imagens, leitura e proxy HLS — sem exigir servidor externo nem internet para o funcionamento local.

## Requisitos

- **Rust** stable (`rustc 1.100.1` validado; mínimo declarado do shell Tauri `1.92`).
- **Node.js** `^20.19.0 || >=22.12.0` e npm (`26.15.0` / `11.21.3` validados).
- **Tauri CLI v2** (apenas para os comandos `cargo tauri ...`):

  ```bash
  cargo install tauri-cli --version "^2" --locked
  ```

- **Desktop**:
  - Windows: WebView2 Runtime (já incluído no Windows 10/11 atualizados) e Build Tools do MSVC.
  - Linux (Debian/Ubuntu): dependências do Tauri v2, por exemplo:

    ```bash
    sudo apt update
    sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file \
      libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
    ```

- **Android (para gerar o APK)**:
  - Android Studio / Android SDK e NDK instalados;
  - Java 17+ (`JAVA_HOME`; o build validado usou o JBR do Android Studio);
  - variáveis `ANDROID_HOME` e `NDK_HOME` apontando para o SDK e o NDK;
  - targets Rust do Android:

    ```bash
    rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
    ```

## Modo Web (standalone / desenvolvimento)

Ideal para iterar no frontend e no backend separadamente, sem Tauri. O backend expõe a mesma API REST e o mesmo proxy usados no app empacotado.

Terminal 1 — backend em `http://127.0.0.1:8787`:

```bash
cd mythra-core
cargo run --bin mythra_server
```

Terminal 2 — frontend em `http://localhost:5173`:

```bash
cd mythra-ui
npm install
npm run dev
```

Abra `http://localhost:5173`. Nesse modo (`window.__TAURI_INTERNALS__` ausente), o cliente usa `VITE_API_URL` ou o padrão `http://127.0.0.1:8787`.

Variáveis do backend standalone:

| Variável | Padrão | Descrição |
|---|---|---|
| `MYTHRA_BIND` | `127.0.0.1:8787` | Endereço de escuta |
| `MYTHRA_DB` | `mythra.db` | Caminho do arquivo SQLite |
| `MYTHRA_PLUGINS_DIR` | `plugins` | Diretório de manifestos de plugins |
| `RUST_LOG` | `mythra_core=info,mythra_server=info` | Filtro de logs |

Para testar o build de produção web (assets relativos com `base: "./"`):

```bash
cd mythra-ui
npm run build
npm run preview
# http://localhost:4173
```

## Modo Desktop (Tauri v2 — Windows/Linux)

Instale o Tauri CLI uma única vez (se ainda não tiver):

```bash
cargo install tauri-cli --version "^2" --locked
```

Na **raiz do monorepo** (`C:\Users\joao\Documents\mythra`):

```bash
# Desenvolvimento: sobe `npm --prefix mythra-ui run dev` e abre a janela Tauri
cargo tauri dev

# Build de produção: roda `npm --prefix mythra-ui run build` e gera o executável/instaladores
cargo tauri build
```

- `cargo tauri dev` usa `build.devUrl` (`http://localhost:5173`) e o `beforeDevCommand` definido em `src-tauri/tauri.conf.json`.
- `cargo tauri build` embute `mythra-ui/dist` (`frontendDist: "../mythra-ui/dist"`) no binário e gera os artefatos em `src-tauri/target/release/` (instaladores em `src-tauri/target/release/bundle/` conforme o sistema operacional).
- O backend embutido persiste SQLite em `{app_data_dir}/mythra.db` e plugins em `{app_data_dir}/plugins/`, onde `app_data_dir` é o diretório de dados do app resolvido por `app.path().app_data_dir()` (Windows `%APPDATA%`, Linux `~/.local/share`, sandbox do Android).

## Modo Android (APK — Tauri v2)

Pré-requisitos: Android SDK + NDK configurados (`ANDROID_HOME`, `NDK_HOME`, `JAVA_HOME`), targets Rust do Android adicionados e Tauri CLI v2 instalado (comandos acima).

Na **raiz do monorepo**:

```bash
# Gera o projeto Android em src-tauri/gen/android (uma única vez; recriar após mudanças estruturais)
cargo tauri android init

# Desenvolvimento em emulador/dispositivo conectado (opcional)
cargo tauri android dev

# Gera o APK
cargo tauri android build --apk
```

O APK é gerado sob `src-tauri/gen/android/app/build/outputs/apk/` (a variante universal fica em `.../apk/universal/release/`). O código Rust compartilhado em `src-tauri/src/lib.rs` marca `run()` com `#[cfg_attr(mobile, tauri::mobile_entry_point)]`, e o servidor embutido usa o mesmo `app.path().app_data_dir()` para o SQLite/plugins dentro do sandbox do Android, escutando em `127.0.0.1` na mesma máquina virtual do processo do app.

### Acesso de rede e servidor embutido no Android

- `src-tauri/gen/android/app/src/main/AndroidManifest.xml` declara `INTERNET` e `ACCESS_NETWORK_STATE`, usa `android:usesCleartextTraffic="true"` e referencia `android:networkSecurityConfig="@xml/network_security_config"`.
- `src-tauri/gen/android/app/src/main/res/xml/network_security_config.xml` libera tráfego cleartext para `127.0.0.1` e `localhost` (e `base-config` cleartext, necessário para mídia HTTP de plugins).
- `src-tauri/gen/android/app/build.gradle.kts` define `manifestPlaceholders["usesCleartextTraffic"] = "true"` também em release.
- `src-tauri/tauri.conf.json` define `"useHttpsScheme": false` na janela principal: a WebView usa `http://tauri.localhost`, a mesma origem HTTP da API local (`http://127.0.0.1:{porta}`), evitando bloqueio de Mixed Content no WebView Android; `"withGlobalTauri": false` mantém a API exposta apenas via imports do `@tauri-apps/api`.
- O servidor embutido (incluindo o proxy) responde em todas as respostas, inclusive no preflight `OPTIONS`, com `Access-Control-Allow-Origin: *`, `Access-Control-Allow-Methods: GET, POST, PUT, DELETE, PATCH, OPTIONS`, `Access-Control-Allow-Headers: *` e `Access-Control-Allow-Private-Network: true` — este último é exigido pelo preflight de Private Network Access do WebView Android ao sair de `tauri.localhost` para `127.0.0.1`.
- `src-tauri/gen/android/app/src/main/java/com/mythra/app/MainActivity.kt` configura edge-to-edge real com `enableEdgeToEdge()`, `WindowCompat.setDecorFitsSystemWindows(window, false)`, barras de status/navegação transparentes com ícones claros (`WindowInsetsControllerCompat`) e `ViewCompat.setOnApplyWindowInsetsListener` aplicando `systemBars() | displayCutout()` como padding nativo no container do WebView — complementando `env(safe-area-inset-*)` para que logo, status da API e controles nunca fiquem sob relógio/bateria/câmera.
- `res/values/themes.xml` e `res/values-night/themes.xml` usam fundo preto fixo e barras transparentes, coerentes com o tema escuro do Mythra.
- O projeto `src-tauri/gen/android` contém essas customizações versionadas; se ele for recriado com `cargo tauri android init`, reaplique os ajustes de manifesto, `network_security_config.xml`, `build.gradle.kts`, `MainActivity.kt` e `themes.xml`.

## Arquitetura do backend embutido

1. **`mythra-core`** (`src/server.rs`, `src/lib.rs`):
   - `mythra_core::server::build_router(database_path, plugins_directory)` monta o estado completo (SQLite, provedores nativos TMDB/Cinemeta/Open Library/AniList, `PluginManager`, proxy HLS) e devolve o `Router` Axum com todas as rotas `/api/*` e `/proxy`. O `reqwest::Client` da API é criado uma vez no bootstrap e reutilizado por provedores/plugins (pool/keep-alive).
   - `ProviderRegistry` executa buscas concorrentes com timeout individual por provedor (`3.5 s` padrão, configurável via `with_search_timeout`), registra falhas/timeouts com `tracing::warn!` e devolve os resultados dos provedores que responderam. Um cache LRU/TTL em memória (`TTL 5 min`, `256` entradas, chave `(query, media_type, provider_id)`) torna buscas repetidas quase instantâneas; instalar/remover/alternar plugins limpa o cache.
   - `GET /api/providers` retorna os grupos legados (`metadata`, `video`, `reading`) e a lista unificada `providers` com `id`, `name`, `media_types` e `capabilities` (`catalog`, `stream`, `reader`). Ex.: AniList é `["catalog"]`; Open Library é `["catalog","reader"]`; plugins de vídeo expõem `stream`.
   - `GET /api/search?q=&type=&provider=id1,id2` aceita filtro opcional de provedores (`provider` ou `providers`) e consulta apenas os selecionados.
   - `GET /api/sources/{provider}/{id}?preferred={provider}` (alias `/api/resolve/...`) é a ponte **Catálogo → Stream/Reader**: quando o item vem de um provedor catalog-only (ex.: AniList), consulta em paralelo os provedores ativos com capacidade `stream`/`reader` usando título, `alternative_titles` (romaji/inglês/nativo) e ano, prioriza o provedor preferido do usuário e retorna apenas candidatos reproduzíveis/legíveis. Se nenhum provedor de reprodução/leitura encontrar o título, retorna `sources: []` e uma mensagem clara — o provedor de catálogo nunca é usado como fonte de stream e `get_streams` de um provedor catalog-only retorna `ProviderNotFound`.
   - `MediaItem` ganhou `alternative_titles` e `year` (AniList preenche com romaji/inglês/nativo + `startDate.year`; plugins podem extrair `alternative_titles` e `year`). Itens de provedores catalog-only não preenchem `stream_url` nem disparam reprodução para o domínio do catálogo.
   - `mythra_core::start_embedded_server(data_dir: PathBuf) -> Result<u16, MythraError>` cria `data_dir`, abre `{data_dir}/mythra.db`, carrega plugins de `{data_dir}/plugins`, faz bind em `127.0.0.1:0` (fallback `127.0.0.1:8787`), sobe o router com `tokio::spawn` e só retorna a porta depois de confirmar que o listener aceita conexões TCP (timeout de 3 s).
   - O middleware de CORS de `build_router` (e o `apply_cors_headers` do proxy HLS) aplica os headers permissivos em todas as respostas, incluindo `OPTIONS` e `Access-Control-Allow-Private-Network: true`.
   - `mythra-core/src/bin/mythra_server.rs` continua funcionando para desenvolvimento web isolado, reutilizando `build_router` com `MYTHRA_BIND`/`MYTHRA_DB`/`MYTHRA_PLUGINS_DIR`.
2. **`src-tauri/src/lib.rs`**:
   - No `.setup`, resolve `app.path().app_data_dir()`, valida que o caminho é absoluto (nunca usa caminho relativo/raiz somente leitura) e chama `std::fs::create_dir_all` antes de iniciar o servidor; `mythra.db`, `plugins/` e o log `backend.log` ficam dentro de `{app_data_dir}`.
   - Registra `BackendState` já em estado `starting` (com `Mutex` + `Condvar`), executa `tauri::async_runtime::block_on(mythra_core::start_embedded_server(app_data_dir))` (runtime Tokio do Tauri) e completa o estado com `BackendStatus { ready, port, api_base_url, error, data_dir }`, sem derrubar o app em caso de falha.
   - A janela `main` é declarada com `"create": false` no `tauri.conf.json` e criada por `WebviewWindowBuilder::from_config` **somente depois** do backend estar pronto. O Tauri cria janelas de configuração antes do hook `.setup`; criar a janela aqui elimina a corrida que abria a WebView Android antes do bind/registro do estado.
   - Expõe `#[tauri::command] fn get_backend_status(...) -> BackendStatus`, `get_api_base_url(...) -> Result<String, String>` e, por compatibilidade, `get_backend_port(...) -> Result<u16, String>`; todos aguardam no `Condvar` (até 10 s) o término da inicialização e, em falha, rejeitam com a mensagem capturada no setup.
   - `run()` tem `#[cfg_attr(mobile, tauri::mobile_entry_point)]` para o template Android.
3. **`mythra-ui/src/api/client.ts`**:
   - `resolveApiBaseUrl()`: se `window.__TAURI_INTERNALS__` existir, chama `invoke("get_api_base_url")` de `@tauri-apps/api/core` com retry a cada 300 ms por até 10 s, cobrindo o boot frio do Android antes de marcar offline; usa `http://127.0.0.1:${port}` com cache em caso de sucesso. Se todas as tentativas falharem, propaga o erro capturado do backend — nunca cai no fallback web `http://127.0.0.1:8787` enquanto o runtime Tauri existir nem memoriza a falha.
   - `fetchWithConnectionRetry()`: no Tauri, falhas de conexão do `fetch` também são repetidas a cada 300 ms por até 10 s antes de gerar o erro “Não foi possível conectar ao Mythra Core em ...”. A cada retry a URL base é reconsultada via IPC (`get_api_base_url`), garantindo o uso da porta dinâmica real e nunca de uma porta fixa desatualizada; no navegador puro o erro aparece imediatamente.
   - No navegador puro (sem `window.__TAURI_INTERNALS__`) usa `VITE_API_URL` ou `http://127.0.0.1:8787`.
   - Novas funções: `getProviders()` (`/api/providers`), `resolveSources(provider, id, preferred?, signal?)` (`/api/sources/...`) e `searchMedia(query, mediaType?, { providerIds?, signal? })`; `isAbortError()` trata cancelamentos sem virar erro de UI. Preferência de fonte é lembrada em `localStorage` (`readPreferredSourceProvider`/`rememberPreferredSourceProvider`).
   - Todas as funções `fetch`, além de `buildProxyUrl()` e `resolvePageAsset()` (agora assíncronos), aguardam a base URL antes de disparar requisições ou montar URLs de `/proxy`.
   - `VideoPlayer` e `Read` foram adaptados para aguardar essas resoluções assíncronas antes de anexar mídia HLS/MP4, baixar legendas e renderizar páginas.
   - **Home/Busca**: `SearchForm` tem debounce de `500 ms` na digitação (rota de busca); o efeito de busca usa `AbortController` e cancela a requisição anterior ao mudar consulta, tipo, fonte ou desmontar/trocar de aba. Chips de fonte ("Todas as fontes" + provedores compatíveis com o tipo de mídia) filtram via `?provider=`.
   - **Watch/Read**: carregam `resolveSources(provider, mediaId, preferred)` em vez de tentar episódios/streams diretamente no provedor de catálogo. Exibem o componente `SourceSelector` ("Fonte de reprodução" / "Fonte de leitura") com os provedores reais encontrados, permitindo alternar a fonte (persistindo a preferência) antes do play/leitura; quando `sources` está vazio mostram a mensagem de que o conteúdo existe apenas no catálogo e sugerem instalar/habilitar um plugin compatível, sem abrir URL do catálogo no player/leitor. Episódios/capítulos, streams/páginas e progresso passam a usar o `provider_id`/`media.id` da fonte ativa.
   - A UI (`App.tsx`/`Navbar.tsx`) exibe o erro de inicialização/health check em um alerta quando o backend está offline e no tooltip do indicador de status.
   - **Safe Areas e responsividade**: `index.css` define `--safe-top/--safe-bottom/--safe-left/--safe-right` com `env(safe-area-inset-*, 0px)`, `--header-safe-top: max(var(--safe-top), 12px)` e `--header-offset`; `body`/`#root`/`.app-shell`/`.app-main` usam `100dvh` com fallback `100vh` e `overflow-x: hidden/clip`. O header (`app-header`) aplica `padding-top: max(env(safe-area-inset-top), 12px)` e insets laterais; a navegação inferior mobile (`app-bottom-nav`) aplica `padding-bottom: var(--safe-bottom)`/laterais; `App` usa `app-shell`/`app-main` compensando header e nav; toolbar e a sidebar do leitor usam `below-header`/`aside-sticky-top`; player fullscreen usa `100dvh` + padding seguro; overlay do modal de plugins usa `modal-safe`; grids usam `grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 2xl:grid-cols-6` dentro de `max-w-[1600px]`; alvos de toque principais têm `min-h-11`/`44px` (chips, seletor de fonte, botões do player/leitor, favoritos, fechar modal).
4. **CSP e permissões** (`src-tauri/tauri.conf.json` e `src-tauri/capabilities/default.json`):
   - `connect-src` permite `'self'`, `asset:`/`http://asset.localhost` (asset protocol), `ipc:`, `http://ipc.localhost`, `http://127.0.0.1:*`, `http://localhost:*`, `ws://127.0.0.1:*` e `ws://localhost:*` (em `csp` e `devCsp`) para chamadas à API local, IPC, asset protocol e HMR;
   - `img-src` permite `asset:`/`http://asset.localhost`, `blob:`, `data:`, `http://127.0.0.1:*` e `http:`/`https:` (capas/páginas de leitores, incluindo `data:` URIs);
   - `media-src` permite `asset:`/`http://asset.localhost`, `blob:`, `data:`, `http:`/`https:` e `http://127.0.0.1:*` para asset protocol, MSE/HLS.js (blobs) e MP4/MKV servidos via `/proxy`;
   - `worker-src 'self' blob:` para o worker do HLS.js; `devCsp` acrescenta permissões inline/eval do Vite HMR apenas em desenvolvimento;
   - a janela `main` usa `"useHttpsScheme": false` (WebView em `http://tauri.localhost`) e `"create": false` (criada após o backend); `app.withGlobalTauri` é `false`;
   - capability `default` concede `core:default` à janela `main` em `["linux", "macOS", "windows", "android", "iOS"]`.

## Espelhos/sub-provedores granulares das extensões

- Cada extensão declara em `mirrors` seus sub-provedores/espelhos com `id`, `name`, `enabled` (ON/OFF), `validation_status` (`validated`/`pending`/`failed`), `last_validated_at`, `last_error`, `media_types`, `headers`, templates e endpoints.
- O estado é persistido no JSON do plugin e na tabela SQLite `plugin_mirrors`; o runtime nunca consulta espelhos com `enabled: false`.
- Rotas REST: `GET /api/plugins` (lista espelhos), `POST /api/plugins/{plugin}/mirrors` (Adicionar provedor +), `PATCH/DELETE /api/plugins/{plugin}/mirrors/{mirror}`, `POST /api/plugins/{plugin}/mirrors/{mirror}/validate` e `POST /api/plugins/{plugin}/validate-all`.
- A validação real usa títulos canônicos de teste do nicho (TMDB 550/IMDb tt0137523 para filmes, TMDB 1399 S01E01 para séries, AniList 1 para anime/mangá, `frankenstein` para livros) e persiste automaticamente `validated` ou `failed` + erro curto.
- Rotas de conteúdo aceitam `?mirror={mirror_id}`/`?preferred_mirror=` e `?lang=`/`?language=`: o espelho escolhido é consultado isoladamente (os demais aparecem como `skipped` no diagnóstico) e o idioma é propagado aos templates e à ordenação de resultados/capítulos.
- Estado dos manifestos oficiais (revisão 6): BR ON Coruja/Kairou (Tucano, Gavião e Jade removidos); EN ON Torrentio/VidLink/Kairou (111Movies removido); Anime ON AniFlow/AniFlow-embed/MegaPlay/Kairou/Goyabu pendente com bypass Cloudflare via WebviewWindow + cf_clearance (AniBD/AniDB, AniNeko e HiAnime removidos; MegaPlay.su OFF); Livros ON Gutendex/Open Library/Archive/Google Books pendente com API key/cache SQLite/backoff 429 (LibGen/libgen.is/Z-Library OFF; Standard Ebooks removido).
- Rodada definitiva (dez/2026): `mythra-core` ganhou PoW nativo do Kairou (`kairou.rs`: challenge/session/nonce SHA-256 de 12 bits com cookie `kairou_playback` em cache e renovação em 403), fallback DoH corrigido para DNS sinkhole `0.0.0.0` (bootstrap `cloudflare-dns.com` via 1.1.1.1/104.16.248.249), validação com timeout de 15s + 1 retry de 500ms, skip de `pages` para capítulos com `download_url`, e migração `mirror_state_revision: 2` no `.state.json` que reconcilia o SQLite/JSON dos plugins oficiais `niche-*` com os manifestos (espelhos `enabled: false` não ficam presos em ON). A UI ganhou o botão **Desativar falhos** no validador.

## Verificação de qualidade

```bash
# mythra-core
cd mythra-core
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets

# mythra-ui
cd ../mythra-ui
npx tsc --noEmit
npm run build

# src-tauri (a partir da raiz)
cd ..
cargo check --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml -- -D warnings
```

### Validação realizada neste ambiente

- `mythra-core`: `fmt --check`, `clippy -D warnings` e **102 testes unitários** passando + 2 testes E2E de integração (`tests/plugin_pipeline_e2e.rs` e `tests/catalog_first_e2e.rs`), incluindo consulta paralela de todos os espelhos ativos com agregação/deduplicação/ordenação por validação e diagnóstico sem early-return, `allow_unsandboxed` propagado ao `StreamSource`, seleção manual de espelho (`?mirror=`) em `/api/streams`, `/api/sources`, `/api/chapters` e `/api/pages`, fallback `{ia_id}` → `{id}` sem abortar espelhos de livros, filtro/priorização de idioma (`pt-BR`/`en`/`es`/`ja`), retry/redirect/User-Agent de navegador + fallback SQLite do Open Library, provedores de anime (AniFlow HLS/embed + MegaPlay embed) validados ao vivo, busca de livros agregando Gutendex/Open Library/Archive/Google Books (API key, cache SQLite, backoff 429 e filtro de leitura livre com has_fulltext/public_scan_b), testes de retomada de download com Range/backoff, modo `all=true` (testar todos sem early-exit/cooldown com timeout individual de 6–8 s) e cache SQLite/429 do Google Books, roteamento de mangá do AniList para leitura, resolução/validação `mode: "embed"` com `kind: "embed"` e placeholders `{tmdb_id}`/`{season}`/`{episode}`, parser Torrentio/Stremio retornando `kind: "magnet"` válido, `cors_headers_are_present_on_preflight_and_regular_responses`, `embedded_server_starts_ready_and_serves_health`, `provider_timeout_does_not_block_fast_providers` (provedor lento de 2 s com timeout configurado em 80 ms não atrasa o provedor rápido), `provider_filter_restricts_search_and_cache_serves_repeats` (filtro `provider` + cache TTL/LRU com 1 chamada ao provedor), `catalog_only_provider_never_returns_direct_streams` (AniList mock catalog-only sem stream direto) e `catalog_item_resolves_sources_through_stream_providers_and_prefers_selected` (ponte Catálogo → Stream + prioridade do provedor preferido).
- `mythra-core` API em execução real (`mythra_server` em porta local): busca global Catalog-First consulta apenas catálogos oficiais (`tmdb`/`cinemeta`, `anilist`, `openlibrary`), sem disparar plugins externos; extensões são acionadas sob demanda por `/api/sources`.
- `mythra-ui`: `npx tsc --noEmit`, `npm run build` e `npm test` sem erros; `dist/index.html` gerado com assets relativos (`./assets/...`). O player (`VideoPlayer.tsx`) renderiza `embed` em `<iframe>` com `sandbox="allow-scripts allow-same-origin allow-forms allow-presentation allow-top-navigation-by-user-activation"`, `allowFullScreen`, `referrerPolicy="origin"` e aviso com botão "Trocar espelho"; quando `allow_unsandboxed` é verdadeiro o atributo `sandbox` é omitido; fontes `magnet` mostram card com **Copiar Magnet Link** e **Abrir em cliente Torrent externo**, sem passar o magnet ao `<video>`. Watch/Read exibem seletor manual de provedor/espelho com **Todos (Auto)** (aborta requisições antigas via `AbortController`, envia `?mirror=`, recarrega fontes do espelho e destaca o ativo no `SourceDiagnosticsPanel`), filtro de idioma em busca/leitura e aviso discreto de cache local do Open Library. `npm test` executa os testes SSR de `embed`, `allow_unsandboxed`, `magnet`, seletor manual, diagnóstico ativo, botão "Testar todos (sem pular)", "Copiar log completo" e "Abrir em WebView nativa" (`scripts/test-video-player.mjs`).
- `src-tauri`: `cargo check --manifest-path src-tauri/Cargo.toml`, `cargo fmt --check` e `cargo clippy --manifest-path src-tauri/Cargo.toml -- -D warnings` sem warnings (Tauri `2.13.1`, `tauri-build 2.8.1`).
- `src-tauri` Android: `cargo check --target aarch64-linux-android --manifest-path src-tauri/Cargo.toml` concluído com sucesso usando NDK 29 (`aarch64-linux-android24-clang`) e `cargo tauri android build --apk --target aarch64 --ci` gerou `src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk` (Android SDK 37, minSdk 24, NDK `29.0.13846066`, Java 25 do JBR do Android Studio), incluindo a compilação do novo `MainActivity.kt` com WindowInsets/edge-to-edge.
- APK inspecionado com `aapt2`: manifesto compilado contém `INTERNET`, `ACCESS_NETWORK_STATE`, `usesCleartextTraffic=true` e `networkSecurityConfig` apontando para `xml/network_security_config`; `assets/tauri.conf.json` empacotado contém `create: false`, `useHttpsScheme: false`, `withGlobalTauri: false` e o novo `connect-src`; `lib/arm64-v8a/libmythra_lib.so` contém os comandos `get_api_base_url`, `get_backend_status`, `get_backend_port` e o header `access-control-allow-private-network`.
- Validação responsiva via Edge headless + CDP em viewports exatos:
  - `360x800` e `412x915`: `grid-cols-2`, sem overflow horizontal (`scrollWidth == innerWidth`), header `padding-top: 12px`, `main` `padding-top: 77px`/`padding-bottom: 80px`, bottom nav visível dentro da viewport, logo e indicador de API sem sobreposição.
  - `768x1024`: `grid-cols-4`, nav desktop visível, sem overflow, padding inferior `16px`.
  - `1920x1080` e `3440x1440`: `grid-cols-6` dentro de `max-w-[1600px]`, sem overflow horizontal.
  - Simulação de safe areas (`--safe-top: 28px`, `--safe-bottom: 20px`) em `360x800`: header `padding-top: 28px`/altura `93px`, `main` `padding-top: 93px`/`padding-bottom: 100px`, bottom nav `padding-bottom: 20px`, logo abaixo da status bar simulada e overflow zero.
  - Watch e Read em `360x800` (via `/api/sources` mock, item AniList catalog-only): seletor “Fonte de reprodução”/“Fonte de leitura” visível, 2 opções de provedor com alvo de toque de `50px` (≥ 44px), sem overflow horizontal.
- Validação de debounce/cancelamento em Edge headless: digitar `fri` → `frieren` com 120 ms entre eventos gerou apenas 2 buscas (inicial + `q=frieren`), cancelando requisições anteriores via `AbortSignal`.
- Simulação do boot frio em navegador headless (build de produção com `window.__TAURI_INTERNALS__.invoke`): com `get_api_base_url` falhando 2 vezes (retry de IPC) e `/api/health` falhando 2 vezes por `fetch`, a UI reconsultou o IPC (5 chamadas no total), repetiu o health check 3 vezes e só então exibiu “API online” usando `127.0.0.1:50872`; com `fetch` sempre falhando, repetiu conexão/IPC a cada 300 ms por ~10 s (`205` chamadas de IPC e `210` de `fetch`), nunca usou a porta `8787` e exibiu o alerta offline com a mensagem “Não foi possível conectar ao Mythra Core em http://127.0.0.1:50872...”.
- Servidor embutido validado em execução real com um runner temporário: `start_embedded_server` retornou uma porta dinâmica (`50872`), criou `mythra.db` + `plugins/` no diretório de dados, respondeu `/api/health`, `/api/providers`, `/api/plugins`, salvou progresso/favoritos no SQLite e serviu o proxy.
- Simulação do runtime Tauri em navegador: a UI dirigiu o tráfego para a porta dinâmica do backend local e abriu o leitor do Frankenstein (Open Library).
- Modo Web standalone revalidado com o build de produção e `mythra_server` em `http://127.0.0.1:8787`: health online, catálogo e API funcionando sem `__TAURI_INTERNALS__`, sem erros de console.
- Não executados neste ambiente: instalação/execução do APK em dispositivo ou emulador Android (nenhum dispositivo conectado no `adb`), `cargo tauri dev` e `cargo tauri build` para desktop; no Windows, o build sem instaladores é `cargo tauri build --no-bundle`.

## Documentação adicional

- `mythra-core/README.md`: modelos, provedores nativos, plugins declarativos, API REST, proxy HLS e variáveis de ambiente.
- `mythra-ui/README.md`: telas, roteamento, player, leitor, extensões e integração com o backend.


## Seguranca local (sessao e SSRF)

- A API local exige X-Mythra-Token (ou 	oken em URLs de midia/proxy). No app Tauri o token e gerado por execucao e obtido via IPC (get_session_token); no servidor standalone use MYTHRA_SESSION_TOKEN e VITE_MYTHRA_TOKEN (ou MYTHRA_ALLOW_PRIVATE_TARGETS=1 apenas em desenvolvimento local).
- CORS aceita somente origens Tauri e, em desenvolvimento, localhost/127.0.0.1.
- A chave TMDB continua armazenada em texto claro no SQLite local (mythra.db); proteja o arquivo/backups ate haver integracao com keychain do sistema.
