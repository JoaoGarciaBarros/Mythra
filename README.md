# Mythra

Agregador de mídia **local-first**, **open-source** e **sem anúncios** para **filmes, séries e animes**, com backend em Rust (`mythra-core`), interface React (`mythra-ui`) e empacotamento **Tauri v2** para **Desktop (Windows/Linux)**, **Android (Mobile)** e **Android TV / Google TV / Fire TV** em um único **APK unificado**.

```text
mythra/
├── mythra-core/          # Núcleo Rust: modelos, provedores, plugins, SQLite, proxy HLS e API Axum
├── mythra-ui/            # Frontend React 19 + TypeScript + Vite + Tailwind (Desktop, Mobile e Modo TV)
└── src-tauri/            # Shell Tauri v2 (Desktop + Android/TV) que embute o servidor do mythra-core
```

No modo empacotado, o Tauri inicia o servidor Axum **dentro do próprio processo Rust do app** em uma porta local dinâmica (`127.0.0.1:0`, com fallback para `8787`). A WebView descobre a URL base via IPC (`get_api_base_url`) com retry no boot frio do Android e passa a usar `http://127.0.0.1:{port}` para API, catálogo, proxy HLS e reprodução.

---

## Principais Recursos

- **Catálogo unificado (`Catalog-First`):** busca concorrente apenas em catálogos oficiais (`TMDB`, `Cinemeta`, `AniList`), acionando plugins/espelhos de reprodução sob demanda ao abrir o título.
- **Pesquisa multilíngue inteligente:** buscar em português, inglês ou título original encontra a mesma obra (ex.: *"A Cabana"* / *"The Shack"*, *"Ataque aos Titãs"* / *"Attack on Titan"*), com normalização de diacríticos, deduplicação por IDs externos e fallback via provedores de metadados (`TMDB` + `AniList` + `synonyms`).
- **Tags/Gêneros com Scroll Infinito Horizontal:** abas **Filmes**, **Séries** e **Animes** organizadas por gêneros reais (Terror, Para a Família, Ação, Ficção Científica, Comédia, Drama, Suspense, Animação, Aventura, etc.) com carregamento automático por página ao rolar para o lado (Desktop/Mobile) ou focar os últimos cards (Modo TV).
- **Modo TV Nativo (Android TV / Google TV / Fire TV):**
  - Detecção automática via `UiModeManager` (`UI_MODE_TYPE_TELEVISION`) e toggle manual em **Ajustes** para testes no PC/tablet.
  - Visual **minimalista monocromático** (preto puro `#000000`, contornos finos brancos e alto contraste para leitura a distância).
  - **Sidebar retrátil** navegável por D-Pad (`Início`, `Pesquisar`, `Minha Lista`, indicador interativo `Status da API` e `Ajustes`).
  - **Pesquisa split-screen** com teclado virtual compacto 6×6 + `ESPAÇO / APAGAR / LIMPAR` que cabe inteiro em 720p/1080p sem scroll, ao lado de grade 3×3 de pôsteres verticais com badge de tipo, favorito e barra de progresso.
  - **Player OSD em tela cheia sem scroll:** controles flutuantes com **Fonte / Servidor**, **Legendas**, **Qualidade**, **Episódios** e troca de espelho preservando o tempo atual (`currentTime`).
  - **Botão Voltar inteligente:** fecha overlays/menus primeiro; nas telas de navegação, leva o foco direto para a sidebar.
  - **Torrentio desativado automaticamente no Modo TV:** tanto no frontend quanto no backend (header `X-Mythra-Tv-Mode: 1`), evitando consultas e streams magnet/torrent em TVs.
- **Downloads offline & Diagnóstico de fontes:** gerenciamento de downloads MP4/HLS, painel de diagnóstico com tempos e status por espelho, seleção manual de fonte/idioma e validação de extensões.
- **Segurança local:** API protegida por token de sessão efêmero (`X-Mythra-Token` / `?token=`) gerado por execução no Tauri e CORS restrito às origens do app/dev.

---

## Requisitos

- **Rust** stable (mínimo do shell Tauri: `1.92`).
- **Node.js** `^20.19.0 || >=22.12.0` e `npm`.
- **Tauri CLI v2:**
  ```bash
  cargo install tauri-cli --version "^2" --locked
  ```
- **Desktop:**
  - Windows: WebView2 Runtime e Build Tools do MSVC.
  - Linux (Debian/Ubuntu):
    ```bash
    sudo apt update
    sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file \
      libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
    ```
- **Android / Android TV:**
  - Android Studio, SDK e NDK configurados (`ANDROID_HOME`, `NDK_HOME`, `JAVA_HOME`, Java 17+).
  - Targets Rust para o **APK unificado 32/64 bits**:
    ```bash
    rustup target add aarch64-linux-android armv7-linux-androideabi
    ```
  - *(Opcional para emulador)*: `i686-linux-android` e `x86_64-linux-android`.

---

## Modo Web (desenvolvimento)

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

Variáveis do backend standalone:

| Variável | Padrão | Descrição |
|---|---|---|
| `MYTHRA_BIND` | `127.0.0.1:8787` | Endereço de escuta |
| `MYTHRA_DB` | `mythra.db` | Caminho do arquivo SQLite |
| `MYTHRA_PLUGINS_DIR` | `plugins` | Diretório de manifestos de plugins |
| `MYTHRA_SESSION_TOKEN` | — | Token de sessão exigido no header `X-Mythra-Token` |
| `MYTHRA_ALLOW_PRIVATE_TARGETS` | `0` | Use `1` apenas em desenvolvimento local |
| `RUST_LOG` | `mythra_core=info,mythra_server=info` | Filtro de logs |

---

## Modo Desktop (Tauri v2 — Windows/Linux)

Na raiz do repositório:

```bash
# Desenvolvimento
cargo tauri dev

# Build de produção (executável + instaladores)
cargo tauri build
```

Os dados locais ficam em `{app_data_dir}` (`%APPDATA%` no Windows, `~/.local/share` no Linux), contendo `mythra.db`, `plugins/` e `backend.log`.

---

## Modo Android & Android TV (APK Unificado)

O mesmo APK funciona tanto em **celulares/tablets** quanto em **Android TV / Google TV / Fire TV**, empacotando ambas as arquiteturas ARM (`arm64-v8a` e `armeabi-v7a`) para compatibilidade com TV Boxes e Smart TVs 32 e 64 bits.

```bash
cd src-tauri
cargo tauri android build --apk --target aarch64 --target armv7 --ci
```

Saída do APK:

```text
src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk
```

Para instalar via `adb`:

```bash
adb install -r "src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk"
```

### Detalhes do suporte Android / TV

- `AndroidManifest.xml` inclui `LEANBACK_LAUNCHER`, banner horizontal (`@drawable/tv_banner`) e todas as `<uses-feature>` marcadas com `android:required="false"`.
- `MainActivity.kt` expõe `isTv()` via `@JavascriptInterface` usando `UiModeManager` (`UI_MODE_TYPE_TELEVISION`), aplica orientação paisagem em TVs e gerencia edge-to-edge / safe areas no celular.
- `RustPlugin.kt` garante que o flavor `universal` sempre inclua `arm64-v8a` + `armeabi-v7a`.
- `minSdk`: `24` (Android 7.0+ / Android TV 9–14).

---

## Arquitetura do Backend e API Principal

- **Provedores nativos:** `TMDB`, `Cinemeta` e `AniList`, com suporte a `genres`, `alternative_titles`, `synonyms` e descoberta paginada por gênero (`GET /api/discover?type=&genre=&page=`).
- **Ponte Catálogo → Stream:** `GET /api/sources/{provider}/{id}?preferred={provider}` consulta provedores ativos sob demanda com suporte a seleção manual de espelho (`?mirror=`), filtro de idioma (`?lang=`) e diagnóstico por espelho.
- **Modo TV na API:** o header `X-Mythra-Tv-Mode: 1` (ou query `tv_mode`) é respeitado em `/api/search`, `/api/discover`, `/api/sources`, `/api/resolve`, `/api/streams`, `/api/settings` e endpoints de plugins — filtrando automaticamente o provedor `torrentio` e streams `magnet:`/`torrent` sem apagar as preferências salvas para Desktop/Mobile.
- **Preferências persistidas:** `GET/PUT /api/settings` inclui `default_provider` (espelhado em `localStorage`).
- **PoW nativo & resiliência:** suporte a challenge PoW do Kairou (`kairou.rs`), fallback DoH, cache LRU/TTL para buscas e `plugin_mirrors` persistido no SQLite.

---

## Verificação e Testes

```bash
# mythra-core
cd mythra-core
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --lib

# mythra-ui
cd ../mythra-ui
npm run build
npm run test

# src-tauri
cd ..
cargo check --manifest-path src-tauri/Cargo.toml
```

---

## Segurança Local

- A API local exige `X-Mythra-Token` (ou `?token=` em URLs de mídia/proxy). No app Tauri o token é gerado por execução e obtido via IPC (`get_session_token`).
- CORS aceita apenas origens Tauri e, em desenvolvimento, `localhost` / `127.0.0.1`.
- A chave TMDB é armazenada em texto claro no SQLite local (`mythra.db`); proteja o arquivo e backups.

---

## Documentação Adicional

- `mythra-core/README.md`: modelos, provedores nativos, plugins declarativos, API REST e proxy HLS.
- `mythra-ui/README.md`: telas, roteamento, Modo TV, player e integração com o backend.