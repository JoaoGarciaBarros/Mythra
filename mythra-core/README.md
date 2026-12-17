# Mythra Core Engine (`mythra-core`)

Motor principal em Rust de um agregador de mídia **local-first** e agnóstico de interface. Unifica **vídeo** (filmes, séries, animes) e **leitura** (mangás, manhwas, livros EPUB/PDF) na mesma biblioteca e nos mesmos modelos.

O projeto nasce como biblioteca + servidor HTTP local de desenvolvimento (`mythra_server`, porta `8787`) para testes no navegador. A camada de rede usa `reqwest` com `rustls` (sem OpenSSL) e o SQLite é embutido via `rusqlite/bundled`, pensando no empacotamento futuro com Tauri v2 para Desktop e Android.

## O que já funciona

- Modelos unificados: `MediaType`, `MediaItem`, `ContentUnit` (`Episode`/`Chapter`, com `download_url` opcional para formatos baixáveis), `StreamSource`, `SubtitleTrack`, `PageSource` (com `content` HTML opcional mantendo `image_url: String`), `WatchProgress`.
- Contratos extensíveis com `#[async_trait]`: `MetadataProvider`, `VideoProvider`, `ReadingProvider`.
- `ProviderRegistry`: busca agregada e concorrente, deduplicação, tolerância a falha parcial, roteamento de detalhes/episódios/streams/capítulos/páginas e registro/remoção em tempo de execução (protegido por `RwLock`).
- **Plugins externos declarativos** (`src/plugins/`): manifestos JSON com capacidades `metadata`/`video`/`reading`, runtime HTTP + extratores `json_path` e `html_css` (GET/POST, templates de URL/corpo, headers padrão), instalados em `./plugins/{id}.json` via REST (JSON inline ou URL remota) e registrados/desregistrados sem reiniciar o servidor. Inclui manifesto de exemplo em `examples/sample_plugin.json`.
- Persistência local-first em SQLite (`mythra.db`): favoritos, histórico/progresso (segundos para vídeo, página 1-based para leitura), "continuar consumindo" e log de mudanças com gancho para sincronização futura.
- Proxy HTTP (`GET /proxy`): CORS permissivo, injeção de headers anti-hotlink, `User-Agent` padrão `Mythra/0.1.0`, streaming de binários via `bytes_stream()`, repasse de `Range`/`206`, reescrita completa de playlists HLS (segmentos, sub-playlists, chaves AES-128, `EXT-X-MAP`, `EXT-X-MEDIA` etc.).
- Leitura completa de livros do Project Gutenberg: busca/detalhes, capítulos HTML/texto + download EPUB, sanitização e paginação (~3.500 caracteres por página) prontas para o leitor da UI.
- Provedores incluídos:
  - `CinemetaProvider` (`MetadataProvider`): filmes e séries via API pública Cinemeta, sem API key.
  - `Open LibraryProvider` (`MetadataProvider` + `ReadingProvider`, `id = openlibrary`): metadados e leitura de livros em domínio público (HTML/texto paginado + EPUB para download).
  - `AniListProvider` (`MetadataProvider`, `id = anilist`): metadados GraphQL de animes, mangás, one-shots e novels (somente metadados; leitura de mangá depende de um futuro `ReadingProvider`).
- Servidor Axum com CORS liberado, respostas JSON e erros tipados.

## Como rodar

Requer Rust stable (testado com `rustc 1.100.1`).

```bash
cd mythra-core
cargo run --bin mythra_server
```

O servidor sobe em `http://127.0.0.1:8787` e cria `mythra.db` no diretório atual.

Variáveis de ambiente opcionais:

| Variável | Padrão | Descrição |
|---|---|---|
| `MYTHRA_BIND` | `127.0.0.1:8787` | Endereço de escuta |
| `MYTHRA_DB` | `mythra.db` | Caminho do arquivo SQLite |
| `MYTHRA_PLUGINS_DIR` | `plugins` | Diretório de manifestos de plugins externos (`*.json`) |
| `RUST_LOG` | `mythra_core=info,mythra_server=info` | Filtro de logs |

Em PowerShell:

```powershell
$env:MYTHRA_DB = ".\data\mythra.db"
cargo run --bin mythra_server
```

Validação:

```bash
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

### Servidor embutido (Tauri / Desktop / Android)

Além do binário standalone, a biblioteca expõe:

```rust
pub async fn mythra_core::start_embedded_server(data_dir: PathBuf) -> Result<u16, MythraError>;
```

Ela cria `data_dir`, abre o SQLite em `data_dir/mythra.db`, carrega plugins de `data_dir/plugins`, faz bind em `127.0.0.1:0` (porta dinâmica escolhida pelo SO, com fallback para `127.0.0.1:8787`), sobe o router Axum completo (`/api/*` + `/proxy`) em uma task Tokio e retorna imediatamente a porta `u16`. O `src-tauri/src/lib.rs` do monorepo chama essa função no `.setup` do app com `app.path().app_data_dir()` e expõe a porta à WebView pelo comando `get_backend_port`.

A montagem do router fica em `mythra_core::server::build_router(database_path, plugins_directory)`, reutilizada tanto por `start_embedded_server` quanto pelo `src/bin/mythra_server.rs`. No modo standalone, `MYTHRA_BIND`, `MYTHRA_DB` e `MYTHRA_PLUGINS_DIR` continuam controlando bind, banco e plugins.

## Estrutura

```text
mythra-core/
├── Cargo.toml
├── Cargo.lock
├── README.md
├── examples/
│   └── sample_plugin.json     # Manifesto de exemplo (Open Library via JSONPath)
└── src/
    ├── lib.rs                 # Reexports, clientes HTTP, start_embedded_server
    ├── server.rs              # Router Axum completo (build_router) + handlers + CORS
    ├── error.rs               # MythraError (thiserror) + IntoResponse JSON
    ├── models.rs              # Modelos unificados
    ├── traits.rs              # MetadataProvider, VideoProvider, ReadingProvider
    ├── registry.rs            # ProviderRegistry + busca agregada + unregister
    ├── plugins/
    │   ├── mod.rs
    │   ├── manifest.rs        # PluginManifest, capacidades, extratores e validação
    │   ├── runtime.rs         # DynamicPluginProvider (HTTP + JSONPath/HTML CSS)
    │   └── manager.rs         # PluginManager persistente + registro dinâmico
    ├── storage/
    │   ├── mod.rs             # StorageRepository + tipos de sync
    │   └── sqlite.rs          # SqliteStorage assíncrono (spawn_blocking)
    ├── proxy/
    │   ├── mod.rs
    │   └── hls_proxy.rs       # Proxy Axum, streaming, CORS, rewrite HLS
    ├── providers/
    │   ├── mod.rs
    │   ├── cinemeta.rs        # MetadataProvider (Cinemeta)
    │   ├── openlibrary.rs        # MetadataProvider + ReadingProvider (Open Library)
    │   └── anilist.rs         # MetadataProvider GraphQL (AniList)
    └── bin/
        └── mythra_server.rs   # Servidor standalone na porta 8787 (reutiliza server::build_router)
```

O diretório `./plugins/` é criado em tempo de execução e ignorado pelo Git; ele guarda os manifestos instalados e o estado persistido `.state.json`.

## API HTTP

Base: `http://127.0.0.1:8787`.

| Método | Rota | Descrição |
|---|---|---|
| GET | `/` | Índice com versão e rotas |
| GET | `/api/health` | `{ "status": "ok", "service": "mythra-core", "version": "0.1.0" }` |
| GET | `/api/providers` | Provedores ativos por capacidade |
| GET | `/api/search?q=&type=&limit=` | Busca agregada; `type` é opcional |
| GET | `/api/details/{provider}/{id}` | Detalhes de mídia |
| GET | `/api/episodes/{provider}/{media_id}` | Episódios (ou filme como unidade única) |
| GET | `/api/streams/{provider}/{episode_id}` | Fontes de vídeo |
| GET | `/api/chapters/{provider}/{media_id}` | Capítulos de leitura |
| GET | `/api/pages/{provider}/{chapter_id}` | Páginas de leitura |
| GET | `/api/progress?media_id=&limit=` | Histórico + `continue_consuming` |
| POST | `/api/progress` | Salva progresso |
| DELETE | `/api/progress/{media_id}/{unit_id}` | Remove progresso (`204` ou `404`) |
| GET | `/api/favorites` | Lista favoritos |
| POST | `/api/favorites` | Salva favorito (upsert por `id`) |
| DELETE | `/api/favorites/{media_id}` | Remove favorito (`204` ou `404`) |
| GET | `/api/plugins` | Lista plugins externos instalados (`{ "plugins": [...] }`) |
| POST | `/api/plugins` | Instala plugin via `{ "manifest": {...} }` ou `{ "url": "https://..." }` (`201`) |
| PATCH | `/api/plugins/{id}` | Ativa/desativa plugin (`{ "enabled": bool }`) |
| DELETE | `/api/plugins/{id}` | Remove plugin, arquivo e registro (`204` ou `404`) |
| GET | `/proxy?url=&headers=` | Proxy de mídia/HLS/imagens |

Tipos de `type` em `/api/search`: `movie`, `series`, `anime`, `manga`, `manhwa`, `book`. O valor é validado; desconhecidos retornam `400`.

Erros seguem o formato:

```json
{
  "error": {
    "code": "provider_not_found",
    "message": "provedor 'x' não está registrado ou não é compatível com esta operação"
  }
}
```

### Exemplos

```bash
# Health
curl http://127.0.0.1:8787/api/health

# Busca Catalog-First (TMDB/Cinemeta, AniList, Open Library)
curl "http://127.0.0.1:8787/api/search?q=matrix&type=movie"

# Fluxo de progresso
curl -X POST http://127.0.0.1:8787/api/progress \
  -H "Content-Type: application/json" \
  -d '{"media_id":"tmdb:550","unit_id":"tmdb:550:movie","progress_seconds_or_page":120,"total":600}'

# Consultar histórico e "continuar consumindo"
curl http://127.0.0.1:8787/api/progress
```

Resposta de `POST /api/progress` (o `updated_at` omitido é preenchido com o instante atual em UTC; timestamps com fuso são normalizados para UTC):

```json
{
  "media_id": "tmdb:550",
  "unit_id": "tmdb:550:movie",
  "progress_seconds_or_page": 120.0,
  "total": 600.0,
  "updated_at": "2026-12-15T12:00:00.000Z"
}
```

`GET /api/progress` retorna `{ "items": [...], "continue_consuming": [...] }`. Itens com 95% ou mais do total são considerados concluídos e saem de `continue_consuming`.

## Proxy de mídia e HLS

```text
GET /proxy?url=<url codificada>&headers=<json codificado>
```

Exemplo em JavaScript (navegador):

```js
const target = "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8";
const customHeaders = {
  Referer: "https://site.example/",
  "User-Agent": "MeuPlayer/1.0",
};
const proxyUrl =
  "http://127.0.0.1:8787/proxy?url=" +
  encodeURIComponent(target) +
  "&headers=" +
  encodeURIComponent(JSON.stringify(customHeaders));
```

Comportamento:

- **Headers**: valores de `headers` viram headers da requisição upstream; nomes são normalizados para minúsculas. `Host`, `Content-Length`, `Accept-Encoding`, `Connection` e outros headers hop-by-hop são ignorados. Sem `User-Agent` customizado, o upstream recebe `Mythra/0.1.0`.
- **Playlists HLS**: respostas com content-type `*mpegurl*` ou URL `.m3u8` com conteúdo textual são lidas com limite de 4 MiB e reescritas. Segmentos, sub-playlists, chaves (`EXT-X-KEY`, `EXT-X-SESSION-KEY`), `EXT-X-MAP` e `EXT-X-MEDIA` passam a apontar para `/proxy?...`, preservando os headers via `headers=<json>`. URIs `data:` e outros esquemas não HTTP(S) são mantidas intactas.
- **Binários**: `.ts`, `.m4s`, `.mp4`, `.mkv`, imagens e chaves são transmitidos em chunks via `bytes_stream()`, sem carregar o arquivo inteiro na RAM. `Range`, `If-Range`, `If-None-Match` e `If-Modified-Since` são repassados; respostas `206` e `Content-Range` são preservadas, permitindo seek em MP4.
- **CORS**: toda resposta de sucesso do proxy recebe `Access-Control-Allow-Origin: *` e expõe `Content-Length`, `Content-Range`, `Accept-Ranges` e `Content-Type`. O servidor também responde a preflight `OPTIONS` para toda a API.
- **Erros upstream**: status de erro do upstream (ex.: `403`, `404`) é repassado com o corpo original (limitado a 64 KiB) e CORS; falhas de rede viram `502` JSON.

> **Segurança**: o proxy é aberto por design para uso local (localhost/Tauri/WebView). Ele permite requisitar URLs arbitrárias a partir da máquina do usuário (risco de SSRF se exposto). Não publique a porta `8787` na internet sem autenticação, allowlist de hosts e limites adicionais. Para uso em produção, considere também bloquear faixas privadas/loopback quando o proxy não for local.

## Leitura: Open Library e AniList

### `Open LibraryProvider` (`src/providers/openlibrary.rs`)

Implementa `MetadataProvider` e `ReadingProvider` com `id = "openlibrary"`. Base padrão: `https://openlibrary.com/books/` — **sempre com barra final**, pois a API real em Cloudflare/Django não responde de forma confiável em `/books?...` ou `/books/{id}` sem a barra (as URLs sem barra podem ficar penduradas até o timeout).

- **Busca**: `GET /books/?search={query}` (`search` com URL encoding) → `MediaItem` com `id = "openlibrary:{book_id}"`, `media_type = book`, `provider_id = openlibrary`, `external_ids.openlibrary`, `poster_url = formats["image/jpeg"]`. A sinopse combina autores, assuntos resumidos (até 4, com contagem dos restantes) e idiomas.
- **Detalhes**: `GET /books/{id}/` → mesmo mapeamento.
- **Capítulos** (`get_chapters`): busca os formatos do livro e devolve:
  - `openlibrary:{id}:html` (`number: 1.0`, `title: "Texto completo"`) quando há `text/html` ou `text/plain; charset=utf-8` (ou qualquer `text/plain` como fallback);
  - `openlibrary:{id}:epub` (`title: "Baixar EPUB"`, `download_url` apontando para o arquivo) quando há `application/epub+zip`. É uma unidade de download direto, não um capítulo paginável — `get_pages` nessa unidade retorna `UnsupportedMediaType`.
- **Páginas** (`get_pages("openlibrary:{id}:html")`):
  1. baixa o HTML (preferido) ou texto UTF-8 com limite de 12 MiB;
  2. remove o cabeçalho/rodapé padrão do Project Gutenberg entre os marcadores `*** START OF THE PROJECT GUTENBERG EBOOK ... ***` e `*** END OF THE PROJECT GUTENBERG EBOOK ... ***` (suporta variações com/sem espaço após os asteriscos);
  3. para HTML, sanitiza com `ammonia`: whitelist de tags de leitura, remove `script`/`style`/`iframe`/`object`/`embed`/`noscript`/`template` **com conteúdo**, remove atributos de evento, bloqueia `javascript:` e URLs relativas e adiciona `rel="noopener noreferrer"` em links;
  4. para texto puro, escapa HTML e converte parágrafos separados por linhas em branco em `<p>...</p>`, quebrando apenas parágrafos individualmente maiores que o limite em fronteiras de palavra;
  5. agrupa blocos (parágrafos, títulos, listas, tabelas, citações etc.) em páginas de aproximadamente `PAGE_TARGET_CHARS = 3500` caracteres visíveis, **sem quebrar parágrafos** (um bloco maior que o limite ocupa uma página própria);
  6. devolve `PageSource { index: 1-based, image_url: "", headers: {}, content: Some(html_sanitizado) }`.

### `AniListProvider` (`src/providers/anilist.rs`)

Implementa `MetadataProvider` com `id = "anilist"`, endpoint `POST https://graphql.anilist.co/` (sem API key). A busca envia a query GraphQL do contrato (`Page(page: 1, perPage: 12) { media(search: $search, type: $type, isAdult: false) { ... } }`) e mapeia `format`:

- `MANGA` | `ONE_SHOT` → `MediaType::Manga`
- `NOVEL` → `MediaType::Book`
- demais formatos → `MediaType::Anime`

`external_ids["anilist"]` guarda o ID numérico; o `MediaItem.id` é `anilist:{id}`. Como o enum `MediaType` do GraphQL só aceita `ANIME`/`MANGA`, o filtro `book` consulta `MANGA` e mantém apenas `NOVEL`; o filtro `manga` consulta `MANGA` e descarta `NOVEL`; `None` consulta os dois tipos. `get_details("anilist:{id}")` usa `Media(id: $id)`. O provedor fornece **apenas metadados** — não há `get_chapters`/`get_pages` para AniList.

As rotas `GET /api/chapters/{provider}/{media_id}`, `GET /api/pages/{provider}/{chapter_id}`, `GET /api/progress` e `POST /api/progress` já são genéricas e funcionam para `Book`, `Manga` e `Manhwa`: a UI salva o progresso de leitura como `(página_atual, total_de_páginas)`, com página baseada em um.

## Extensões externas (plugins declarativos)

O Mythra aceita provedores externos **sem recompilar**: um plugin é um manifesto JSON salvo em `./plugins/{id}.json` (diretório configurável por `MYTHRA_PLUGINS_DIR`). Na inicialização, o `PluginManager` lê todos os `*.json` não ocultos, ignora arquivos inválidos com log de aviso e registra os habilitados no `ProviderRegistry`, que é mutável em tempo de execução (`Arc<RwLock<ProviderRegistry>>`).

O diretório `plugins-catalog/` traz 5 extensões oficiais por nicho, instaláveis pelo `PluginManager` ou em 1 clique na tela **Extensões** da UI:

- `niche-movies-series-br.json` — Filmes & Séries BR (`video`, resolução direta por `tmdb_id`/`imdb_id`): Coruja (`v2.watchplay.shop`, `mode: "embed"`, validado em iframe sandbox, PT-BR Dub) e Kairou (`mode: "auto"`, PoW nativo SHA-256, `enabled: true`, validado ao vivo em Matrix 603 e Breaking Bad 1396 S01E01) ativos; SuperFlixAPI (TLS/DNS), Pomfy (HTTP 403), SuperFlixAPI .lat (portal ISP), Tucano (anúncio/stream 502), Gavião, Zephyr (template movie/{tmdb_id}) e Jade (template movie/{tmdb_id}) desativados com motivo em `note`/`last_error`.
- `niche-movies-series-en.json` — Filmes & Séries EN (`video`, resolução direta por `tmdb_id`/`imdb_id`): Torrentio (`mode: "stremio"`), VidLink e AutoEmbed (`allow_unsandboxed: true`) ativos/validados, além do Kairou com PoW nativo (`enabled: true`, validado em Matrix 603); VidSrc (rotação vidsrc.me/.to/.cc/.pro/.xyz com timeout 15s + retry), EmbedWave, VidFast, 111Movies (Cloudflare) e BingeAPI (.com 404/.st bloqueado) desativados com motivo real.
- `niche-manga-manhwa.json` — Mangá & Manhwa (`metadata` + `reading`): Mangapill e WeebCentral (HTML/CSS) ativos/validados; Comick (`api.comick.io`, fallback DoH testado, timeout sem resposta) desativado; MangaDex (PoW/Anubis, `Desafio/Cloudflare`), Mangafire (VRF/URL + respostas cifradas) e Sakuramangas (Cloudflare Precursor + payloads cifrados/worker) desativados.
- `niche-books-comics.json` - Livros & HQs (`metadata` + `reading`): Open Library (timeout 15s + retry; `&language` omitido quando vazio/Todos), Internet Archive (cláusula `AND language:()` omitida quando vazio/Todos; URL de teste fixa `dom casmurro&rows=5`), Standard Ebooks e LibGen (`libgen.la` primário + `libgen.li` fallback, timeout 15s; regex de busca aceita md5 via `/ads.php` ou `/get.php`; detalhes com capa opcional; download PDF/EPUB via `/ads.php` -> `/get.php` -> `booksdl.lc`) ativos/validados; Open Library (DoH tentado, timeout/DNS), Google Books (HTTP 429), `libgen.is` (DNS/timeout) e Z-Library (DiamWall HTTP 513/517) desativados.
- `niche-anime.json` - Animes (`video`, resolução direta por `anilist_id`): AniFlow (JSON/HLS + fallback embed), MegaPlay (embed) e Kairou (PoW nativo SHA-256; validado ao vivo em Frieren EP1 AniList 154587 com Sakura HLS + Kaze MP4) ativos; AniBD (HTTP 404), MegaPlay.su/AniNeko/HiAnime (DNS), Goyabu (Cloudflare Turnstile) desativados. Episódios são sintetizados pelo AniList e títulos alternativos ficam disponíveis no contexto dos templates.

### Manifesto

Exemplo mínimo (o arquivo completo e funcional está em `examples/sample_plugin.json`):

```json
{
  "id": "meu-catalogo",
  "name": "Meu Catálogo",
  "version": "1.0.0",
  "author": "Você",
  "description": "Metadados e leitura de um catálogo público.",
  "capabilities": ["metadata", "reading"],
  "default_media_type": "book",
  "default_headers": { "Referer": "https://exemplo.com/" },
  "endpoints": {
    "search": {
      "url_template": "https://exemplo.com/api/search?q={query}",
      "method": "GET",
      "extractor": {
        "type": "json_path",
        "root_path": "/results",
        "fields": {
          "id": "id",
          "title": "title",
          "synopsis": "summary",
          "poster_url": "cover",
          "external_ids.exemplo": "id"
        }
      }
    },
    "details": {
      "url_template": "https://exemplo.com/api/items/{id}",
      "extractor": {
        "type": "json_path",
        "root_path": "",
        "fields": { "id": "id", "title": "title", "synopsis": "summary" }
      }
    }
  }
}
```

- **`id`**: único, minúsculo (`[a-z0-9_-]`, 1–64 caracteres); não pode ser um ID nativo reservado (`anilist`, `cinemeta`, `tmdb`, `openlibrary`, `mythra`) nem conter traversal (`../`). Também é o nome do arquivo `{id}.json`.
- **`capabilities`**: subconjunto não vazio de `metadata`, `video`, `reading`. Cada capacidade registra a mesma instância de `DynamicPluginProvider` na trait correspondente do `ProviderRegistry` (`MetadataProvider`, `VideoProvider`, `ReadingProvider`).
- **Endpoints obrigatórios**: `metadata` exige `search` e `details`; `video` exige `streams` (e `episodes` quando o plugin não usa resolução direta por `requires_ids`); `reading` exige `chapters` e `pages`.
- **`endpoint`**: `url_template`, `method` (`"GET"` padrão ou `"POST"`), `body_template` opcional e `extractor`.
  - **Multi-fontes / fallback**: cada ação aceita o formato único acima (retrocompatível), um array ordenado de especificações ou um bloco `{ "fallbacks": [ ... ] }` (com `min_timeout_ms` opcional no bloco ou em cada espelho). O runtime tenta os espelhos em ordem e parte para o próximo em caso de erro de rede, HTTP `>= 400`, timeout (padrão `8000 ms`), página HTML de desafio/Cloudflare ou lista vazia.
  - Placeholders aceitos em URL e corpo: `{query}`, `{id}`, `{unit_id}`, `{page}`, `{imdb_id}`, `{tmdb_id}`, `{anilist_id}`, `{ia_id}`, `{season}`, `{episode}`, `{media_type}`, `{base_url}`, `{title}`, `{alternative_titles}`, `{year}`, `{language}`, `{lang}`, `{language_iso}` e `{language_name}`. Os IDs externos são extraídos automaticamente do `id` ou de `external_ids` mapeados no `MediaItem` (ex.: `imdb`/`imdb_id`, `tmdb`/`tmdb_id`, `anilist`/`anilist_id`, `ia`/`ia_id`); temporada/episódio vêm das unidades geradas em `episodes`. `{ia_id}` faz fallback para `{id}` quando este for um identificador plausível do Archive (sem `/`), e parâmetros opcionais de idioma vazios são removidos do template. Placeholders obrigatórios sem valor falham apenas aquele espelho e aparecem no diagnóstico; os demais espelhos continuam em paralelo. Na URL são percent-encoded; no `body_template` recebem escape de string JSON.
  - Em `POST` com `body_template`, o runtime envia `Content-Type: application/json` caso nenhum header padrão já defina esse header.
- **`default_headers`** (opcional): injetados em toda requisição do plugin e mesclados (em minúsculas) nos `headers` de `StreamSource`/`PageSource`, chegando ao `/proxy`. Nomes hop-by-hop/gerenciados (`Host`, `Connection`, `Content-Length`, `Accept-Encoding`, `Transfer-Encoding`, `TE`, `Trailer`, `Keep-Alive`, `Upgrade`) são rejeitados na validação; headers extraídos via `headers.<Nome>` sobrepõem os padrões.
- **`default_media_type`** (opcional): usado quando o campo `media_type` não é extraído. Sem ele, plugins somente de leitura viram `book` e os demais `movie`.

### Extratores

**`json_path`** (`{ "type": "json_path", "root_path": "...", "fields": { ... } }`):

- `root_path` seleciona a raiz dos itens: `""`/`"/"` (resposta inteira), JSON Pointer (`"/results"`) ou caminho com ponto (`"data.results"`). Um array gera um registro por elemento; um objeto gera um único registro.
- Os caminhos em `fields` aceitam chave simples (`"title"`), caminho com ponto (`"show.name"`, `"items.0.id"`), `$.caminho` ou JSON Pointer (`"/formats/image~1jpeg"`, onde `~1` escapa `/`). Valores em `fields` também podem ser templates com placeholders resolvidos no item/raiz (ex.: `"https://covers.openlibrary.org/b/id/{cover_i}-L.jpg"`).
- `image_url_template` opcional monta `image_url` por item a partir do documento raiz e do valor selecionado (`{item}`), ex.: `"{baseUrl}/data/{chapter.hash}/{item}"` sobre `root_path: "/chapter/data"` (MangaDex `/at-home/server/{unitId}`). `value_maps` opcional normaliza valores extraídos por campo (ex.: `originalLanguage: "ko"` → `media_type: "manhwa"`).
- Valores escalares (string, número, booleano) são convertidos para texto e sofrem `trim`; `null`, objetos, arrays e strings vazias são ignorados.

**`html_css`** (`{ "type": "html_css", "item_selector": "article.book", "fields": { "id": { "selector": "article.book", "attribute": "data-id" }, "title": { "selector": "h3 a", "attribute": "text" }, "synopsis": { "selector": ".summary" } } }`):

- `item_selector` identifica cada item repetível; os seletores de campo podem casar com o próprio elemento do item ou com um descendente.
- Em `fields`, cada regra é `{ "selector": "...", "attribute": "..." }`. Sem `attribute` (ou `"text"`) extrai o texto normalizado (espaços colapsados); `"html"`/`"inner_html"` extrai o HTML interno; qualquer outro valor lê o atributo indicado (`href`, `src`, `data-id` etc.).

### Campos semânticos e mapeamento

| Endpoint | Campos reconhecidos |
|---|---|
| `search` / `details` | `id` e `title` (obrigatórios), `synopsis`, `poster_url`, `banner_url`, `media_type`, `external_ids.<nome>` |
| `episodes` | `id` (obrigatório), `title`, `season`, `number`, `air_date` |
| `chapters` | `id` (obrigatório), `title`, `volume`, `number`, `scanlator`, `download_url` |
| `streams` | `url` (obrigatório), `quality`, `format`, `headers.<Nome>` |
| `pages` | `image_url` ou `content` (ao menos um), `index`, `headers.<Nome>` |

- Registros de busca sem `id`/`title` são ignorados; o filtro de `media_type` do `/api/search` é aplicado sobre o tipo extraído ou o `default_media_type`.
- Em `details`, uma resposta sem registros mapeáveis gera `NotFound`; registros presentes porém sem `id`/`title` geram `InvalidResponse`.
- Em `episodes`/`chapters`, `number` assume a posição (1-based) quando ausente e `season` assume `1`; títulos padrão são “Episódio N” / “Capítulo N”.
- Em `streams`, a URL precisa ser `http(s)` (absoluta ou relativa à URL final da resposta) e o formato é lido de `format` ou inferido pela extensão (`m3u8` → `hls`, `mp4`, `mkv`). O campo `kind` (`hls`/`mp4`/`embed`/`magnet`) é serializado em `StreamSource` e derivado de `format` quando ausente (retrocompatibilidade).
- Em `pages`, `index` assume a posição + 1; `image_url` aceita URL relativa/absoluta `http(s)` ou `data:`; `content` é repassado como HTML.
- URLs relativas de `poster_url`, `banner_url`, `download_url`, `url` e `image_url` são resolvidas contra a URL final da resposta (após redirects). Respostas de plugins são limitadas a 8 MiB (manifestos remotos a 256 KiB).

### Espelhos/sub-provedores granulares

Cada extensão pode declarar `mirrors` (lista de sub-provedores com `id`, `name`, `enabled`, `mode` — `auto`/`embed`/`stremio` —, `allow_unsandboxed` opcional, `validation_status`, `last_validated_at`, `last_error`, `media_types`, `headers`, `url_template`/`stream_url_template`, `endpoints` e `note` opcional). O runtime consulta todos os espelhos habilitados em paralelo (timeout individual padrão de 8 s), agrega e deduplica as fontes ordenando por `validated > pending > failed`, e nunca consulta `enabled: false` (que aparece apenas como `ignored_off` no diagnóstico). Espelhos `mode: "embed"` tentam extração direta/sniffer (HLS/MP4/iframe/scripts) e, se não houver mídia direta, validam HTTP 200 + HTML de player (sem 404/Cloudflare) e retornam `StreamSource { kind: "embed", url, headers }`. Espelhos `mode: "stremio"` convertem `streams[].infoHash` em `magnet:?xt=urn:btih:...` com `kind: "magnet"`. Manifestos legados sem `mirrors` são migrados automaticamente agrupando os fallbacks por host. O estado é persistido no JSON do plugin e no SQLite (`plugin_mirrors`).

Rotas REST:

| Método | Rota | Descrição |
|---|---|---|
| GET | `/api/plugins` | Inclui `mirrors` completos de cada plugin |
| POST | `/api/plugins/{plugin_id}/mirrors` | Adiciona espelho customizado (`name`, `url_template`, `media_types`, `headers`) como `pending`/`enabled: true` |
| PATCH | `/api/plugins/{plugin_id}/mirrors/{mirror_id}` | Alterna ON/OFF ou edita nome/URL/headers/media_types |
| DELETE | `/api/plugins/{plugin_id}/mirrors/{mirror_id}` | Remove o espelho |
| POST | `/api/plugins/{plugin_id}/mirrors/{mirror_id}/validate` | Valida somente aquele espelho ponta a ponta e persiste `validated`/`failed` |
| POST | `/api/plugins/{plugin_id}/validate-all` | Valida todos os espelhos do plugin |

A validação real usa títulos canônicos do nicho (filme TMDB 550/IMDB tt0137523, série TMDB 1399 S01E01, anime/mangá AniList 1, livro `frankenstein`; o espelho `kairou` usa Matrix 603, Breaking Bad 1396 e Frieren 154587) e verifica HTTP, extração de streams/embeds/playlist ou páginas de leitura. Cada validação individual tem timeout de 10 s; a resolução sob demanda usa 8 s por endpoint. Espelhos `mode: "embed"` são considerados `validated` quando respondem HTTP 200 com HTML real de player (não falham por "Seletor Vazio").

### Rede, DoH e headers automáticos

- Os clientes HTTP compartilhados (`build_api_client`, `build_proxy_client` e instalação de plugins) usam resolução DNS do sistema com fallback automático **DNS-over-HTTPS** via Cloudflare (`https://1.1.1.1/dns-query`) e Google (`https://8.8.8.8/resolve`, `https://dns.google/resolve`) quando o DNS do sistema falha.
- Requisições de espelhos/plugins e o `/proxy` enviam automaticamente `User-Agent` moderno de navegador e `Referer: https://{host}/` derivado do host real quando não declarados explicitamente.

### Gerenciamento e persistência

- `PluginManager::load(dir, registry, client)` cria o diretório se necessário, carrega os manifestos e registra os habilitados. O estado `enabled` fica em um sidecar oculto `./plugins/.state.json` (`{ "disabled": ["id"] }`), preservando os manifestos puramente declarativos.
- `install_from_json` valida o schema e os headers padrão, salva `plugins/{id}.json` e registra o provider imediatamente. IDs duplicados retornam `400` (remova antes de reinstalar).
- `install_from_url` baixa o manifesto via `http(s)` (timeout de 20 s, até 5 redirects, 256 KiB) e delega para `install_from_json`.
- `toggle_plugin(id, enabled)` persiste o estado e registra/desregistra o provider em runtime; `uninstall_plugin(id)` apaga o arquivo, remove o provider e limpa o estado.
- Os handlers REST leem um snapshot clonado do `RwLock` antes de aguardar a rede, então instalar/remover plugins nunca bloqueia buscas em andamento.
- **Segurança**: manifestos podem apontar para URLs arbitrárias e definir headers; instale apenas extensões de fontes confiáveis. O backend não executa código nativo nem JavaScript do plugin. O `sample_plugin.json` é somente de metadados e consulta a API pública real do Open Library (`GET https://openlibrary.com/books/?search={query}` e `GET https://openlibrary.com/books/{id}/`), usando `root_path: "/results"`, `poster_url: "/formats/image~1jpeg"` e `default_media_type: "book"`.

Exemplos de uso das rotas:

```bash
# Instalar a partir de uma URL remota
curl -X POST http://127.0.0.1:8787/api/plugins \
  -H "Content-Type: application/json" \
  -d '{"url":"https://exemplo.com/plugin.json"}'

# Listar, desativar e remover
curl http://127.0.0.1:8787/api/plugins
curl -X PATCH http://127.0.0.1:8787/api/plugins/sample-openlibrary \
  -H "Content-Type: application/json" -d '{"enabled":false}'
curl -X DELETE http://127.0.0.1:8787/api/plugins/sample-openlibrary
```

```powershell
# Instalar o manifesto de exemplo inline (PowerShell)
$manifest = Get-Content .\examples\sample_plugin.json -Raw | ConvertFrom-Json
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8787/api/plugins `
  -ContentType 'application/json' -Body (@{ manifest = $manifest } | ConvertTo-Json -Depth 20)
```

## Decisões de arquitetura

- **IDs opacos com prefixo de tipo no Cinemeta**: o endpoint de detalhes exige `movie` ou `series`; por isso o `MediaItem.id` é `movie:tt...` ou `series:tt...` e o ID IMDb puro fica em `external_ids["imdb"]`. `get_details("tt...")` sem prefixo tenta `movie` e depois `series`.
- **Busca agregada resiliente**: provedores são consultados em paralelo. Falhas individuais são logadas e ignoradas se ao menos um provedor compatível responder; se todos os consultados falharem, o primeiro erro é propagado. Se nenhum provedor suportar o tipo pedido, o resultado é uma lista vazia.
- **Progresso**: `progress_seconds_or_page` e `total` são `f64` e precisam ser finitos, com `0 <= progresso <= total` e `total > 0`. A regra de conclusão (95%) fica em `COMPLETION_THRESHOLD` e é aplicada tanto em Rust quanto no SQL.
- **SQLite assíncrono sem runtime extra**: uma `Connection` única protegida por `Mutex` é acessada dentro de `tokio::task::spawn_blocking`; nenhuma operação de banco bloqueia o executor Tokio. WAL, `busy_timeout` e transações são habilitados.
- **Gancho de sync**: toda mutação local grava um registro em `sync_log` (`changes_since(since, limit)`); `apply_remote_change` aplica mudanças remotas com origem `remote`. O log guarda a origem para o sincronizador enviar apenas `SyncOrigin::Local` e evita reprocessar mudanças recebidas. Ainda não há resolução de conflitos nem transporte de sync — o gancho é intencionalmente mínimo.
- **TLS**: `reqwest 0.12` com `default-features = false` e `rustls-tls` (provedor `ring`, raízes webpki). Não há `native-tls`, `openssl-sys` nem exigência de OpenSSL no sistema. O SQLite é a única dependência com código C embutido, conforme pedido (`rusqlite/bundled`).

## Provedores e APIs pesquisados

A tabela abaixo separa o que está implementado do que foi levantado como próximo candidato. A regra do projeto é integrar apenas fontes e APIs legítimas: **não foram pesquisados nem incluídos scrapers de sites piratas, addons de terceiros que distribuem conteúdo protegido sem autorização, extensões do Mihon ou provedores de IPTV/streams não licenciados**. O `VideoProvider` aceita qualquer fonte que o operador tenha direito de usar (conteúdo próprio, domínio público, APIs oficiais, provedores licenciados).

### Implementados

| Provedor | Trait | Autenticação | Endpoints usados | Status / observações |
|---|---|---|---|---|
| **Cinemeta** | `MetadataProvider` | Nenhuma | `GET https://v3-cinemeta.strem.io/catalog/{movie\|series}/top/search={query}.json`; `GET /meta/{movie\|series}/{imdb_id}.json` | Implementado em `providers/cinemeta.rs`. Cobre filmes e séries; não fornece streams. A validação ao vivo neste ambiente falhou por TLS/DNS do ambiente, então o adaptador foi testado contra um servidor mock com o formato real dos endpoints. |
| **TMDB** | `MetadataProvider` | API Key/Bearer Token (`TMDB_API_KEY` ou `/api/settings`) | `GET /search/movie`, `/search/tv`, `/movie/{id}`, `/tv/{id}`, `/tv/{id}/season/{n}` | Implementado em `providers/tmdb.rs`; fallback automático para Cinemeta sem chave. |
| **Open Library** | `MetadataProvider` + `ReadingProvider` | Nenhuma | `GET https://openlibrary.com/books/?search={query}`; `GET https://openlibrary.com/books/{id}/` | Implementado em `providers/openlibrary.rs`. Validado ao vivo: busca “frankenstein” retornou 8 livros; o livro #84 gerou capítulos `:html` + `:epub` e 133 páginas sanitizadas em ~1,2 s. A barra final nas URLs é obrigatória no ambiente real. EPUB é oferecido como download direto (`download_url`). |
| **AniList** | `MetadataProvider` | Nenhuma para consultas públicas (OAuth só para listas do usuário) | `POST https://graphql.anilist.co/` com `Page(page: 1, perPage: 12) { media(search: $search, type: $type, isAdult: false) { ... } }`; `Media(id: $id)` | Implementado em `providers/anilist.rs`. Cobre animes, mangás (`MANGA`/`ONE_SHOT`) e novels (`NOVEL` → `Book`). Somente metadados (não fornece páginas). Neste ambiente a validação ao vivo falhou com `TLS handshake eof` no handshake `rustls` contra `graphql.anilist.co`; o adaptador foi validado com servidor mock e a query/aplicação dos filtros foi coberta por testes. |

### Metadados de vídeo/anime

| Provedor | Trait alvo | Autenticação | Endpoints principais | Observações |
|---|---|---|---|---|
| **TMDB** (The Movie Database) | `MetadataProvider` | API Read Access Token (gratuito) em `Authorization: Bearer ...` | `GET https://api.themoviedb.org/3/search/movie?query=`; `/search/tv?query=`; `/movie/{id}`; `/tv/{id}`; imagens em `https://image.tmdb.org/t/p/w500{poster_path}` | Ótimo substituto/complemento do Cinemeta; fornece IDs IMDb/TMDB e imagens. `GET /movie/{id}/watch/providers` (dados JustWatch por região) serve para uma camada de "onde assistir legalmente", não para extrair streams. Exige atribuição nos termos do TMDB. Não testado ao vivo por precisar de chave. |
| **OMDb** | `MetadataProvider` | API key gratuita | `GET https://www.omdbapi.com/?apikey=...&s=...&type=movie`; `?i=tt...&plot=full` | Metadados e notas (IMDb, Rotten Tomatoes); não fornece streams. Útil como enriquecimento, não como fonte primária. |
| **TVmaze** | `MetadataProvider` / catálogo de episódios | Nenhuma | `GET https://api.tvmaze.com/search/shows?q=...`; `GET https://api.tvmaze.com/shows/{id}/episodes` | Boa lista de episódios/temporadas para séries; verificar termos de atribuição. Não fornece streams. |
| **Jikan v4** | `MetadataProvider` + lista de episódios | Nenhuma | `GET https://api.jikan.moe/v4/anime?q=...&limit=...`; `/anime/{mal_id}/full`; `/anime/{mal_id}/episodes`; `/manga?q=...` | API não oficial sobre MyAnimeList; boa para episódios e IDs MAL. Possui rate limits públicos; cachear agressivamente. |

### Leitura (mangá, manhwa, livros)

| Provedor | Trait alvo | Autenticação | Endpoints principais | Observações |
|---|---|---|---|---|
| **Open Library** | `MetadataProvider` para `Book` | Nenhuma | `GET https://openlibrary.org/search.json?q=...`; `GET /works/{key}.json`; capas em `https://covers.openlibrary.org/b/id/{cover_i}-L.jpg` | Verificado ao vivo (`200`). Excelente camada de metadados/capas/ISBN; obras com `ebook_access: "borrowable"` dependem do empréstimo do Internet Archive (não são download livre). |
| **Internet Archive** | `ReadingProvider`/metadados e `VideoProvider` (conteúdo em domínio público) | Nenhuma para leitura; empréstimo para obras protegidas | `GET https://archive.org/advancedsearch.php?q=...&fl[]=identifier&fl[]=title&rows=50&output=json`; `GET https://archive.org/metadata/{identifier}`; arquivos em `https://archive.org/download/{identifier}/{filename}` | Candidato forte para EPUB/PDF e filmes em domínio público. A resolução DNS de `archive.org` falhou neste ambiente durante a checagem; validar em rede normal. Respeitar obras "borrowable" e direitos autorais. |
| **MangaDex API v5** | `ReadingProvider` para `Manga`/`Manhwa` | Nenhuma para catálogo público (OAuth opcional para listas/feed pessoal) | `GET https://api.mangadex.org/manga?title=...&limit=...&includes[]=cover_art`; `GET /manga/{id}/feed?translatedLanguage[]=pt-br&order[chapter]=asc&includes[]=scanlation_group`; `GET /at-home/server/{chapterId}` → `baseUrl`, `chapter.hash`, `chapter.data[]`/`dataSaver[]`; páginas em `{baseUrl}/data/{hash}/{filename}` | Candidato natural para `ReadingProvider`, mas **não implementado nesta entrega**. Requer filtrar `contentRating` (ex.: `safe`/`suggestive`), respeitar rate limits e os termos da API, e só consumir obras para as quais você tenha direito de leitura na sua jurisdição. A API não foi verificada ao vivo aqui (DNS indisponível no ambiente). |
| **Comic Vine** | Metadados de quadrinhos (exigiria `MediaType::Comic`) | API key | `GET https://comicvine.gamespot.com/api/volumes/?api_key=...&format=json&query=...`; `/issues/?api_key=...&format=json&filter=volume:{id}` | Metadados de HQs ocidentais, sem imagens de páginas. Limite oficial de 200 requisições por recurso por hora. Não cobre mangá/manhwa. |

### Vídeo legal / "onde assistir"

| Fonte | Integração sugerida | Autenticação | Observações |
|---|---|---|---|
| **TMDB Watch Providers** | Camada de disponibilidade legal (não é `StreamSource`) | Mesma chave do TMDB | `GET /3/movie/{id}/watch/providers` e `/3/tv/{id}/watch/providers` retornam `flatrate`, `rent`, `buy` por região e link JustWatch. A UI pode exibir "Disponível na Netflix (BR)" e abrir o app/site oficial; não há URL de stream direta. |
| **YouTube Data API v3 + IFrame Player** | `VideoProvider` exige extensão do modelo | API key (quota diária) | `GET https://www.googleapis.com/youtube/v3/search?part=snippet&type=video&q=...&key=...`; `videos?part=contentDetails,status&id=...`. O player oficial é incorporado via IFrame, não como `.m3u8`/`.mp4`; seria necessário um tipo de stream `Embed` ou um campo `external_url` em `StreamSource`. |
| **Blender Open Movies / acervos públicos** | `VideoProvider` | Nenhuma | Filmes abertos e acervos públicos podem ser expostos por extensões/plugins declarativos. |

### Próximos passos sugeridos

1. Implementar `TvmazeProvider`/`JikanProvider` para enriquecer episódios de séries/animes; usar TMDB para parear IDs e disponibilidade legal.
2. Implementar um `ReadingProvider` para MangaDex (ou fonte licenciada) com filtros de conteúdo, rate limit e cache — o leitor da UI já suporta páginas em imagem via `/proxy`, modo paginado e cascata/Webtoon.
3. Evoluir o EPUB do Open Library de download direto para leitura interna (parser EPUB → capítulos/páginas) e adicionar `TMDBProvider` opcional via `MYTHRA_TMDB_TOKEN`.
4. Evoluir o sistema de plugins: cache configurável por endpoint, paginação real via `{page}`, operadores adicionais de extração (ex.: listas em HTML, regex), verificação de assinatura/hash para manifestos remotos e um catálogo comunitário de extensões.
5. Empacotar com Tauri v2: mover o servidor para uma porta dinâmica em `127.0.0.1`, restringir CORS/Origins e proteger o proxy com token local; no Android, usar o runtime Tokio embutido e SQLite em diretório privado do app.
6. Transporte de sincronização (E2E ou servidor próprio) usando `changes_since`/`apply_remote_change`, com resolução de conflitos por `updated_at`.

## Validação realizada

- `cargo fmt --all --check`: OK.
- `cargo check --all-targets`: OK.
- `cargo clippy --all-targets -- -D warnings`: OK, sem warnings.
- `cargo test --all-targets`: **80 testes unitários + 2 testes de integração E2E** (modelos/idioma, storage/SQLite/sync, registry Catalog-First, TMDB/Cinemeta/AniList/Open Library com mocks, proxy HLS, espelhos granulares com toggle/validação/persistência, seleção manual de espelho, fallback `{ia_id}` sem abortar outros espelhos, filtro/ordenação de idioma, retry/redirect/cache local do Open Library, Open Library com mock HTML/JSON + sanitização/paginação, AniList GraphQL com mock e episódios sintéticos por contagem, manifesto/validação de plugins incluindo `niche-anime`, runtime JSONPath e HTML CSS com servidores mock incluindo POST + headers padrão + URLs relativas, fallback entre espelhos com 503/desafio HTML/lista vazia/timeout, interpolação `image_url_template` do MangaDex, encadeamento `{imdb_id}`/`{tmdb_id}`/temporada/episódio, parse dos 5 manifestos de nicho, resolução/validação `mode: "embed"` (HTTP 200 + player real, `kind: "embed"`), parser `mode: "stremio"` com magnet válido, DoH fallback e gerente de plugins com instalação por JSON/URL, desativação/reativação persistente, reload, remoção e limpeza de registro).
- Teste ponta a ponta de vídeo com o binário real na porta `8787`: health, busca, detalhes, episódios, streams, 404 JSON, progresso, favoritos, preflight CORS, playlist HLS real da Mux reescrita e consumida até um segmento `.ts`, e MP4 do W3C via proxy com `Range` retornando `206` e exatamente os bytes solicitados.
- Teste ao vivo de leitura com o Open Library real: `/api/search?q=frankenstein&type=book` → 8 livros em ~0,18 s; `/api/details/openlibrary/openlibrary:84`; `/api/chapters/openlibrary/openlibrary:84` → `openlibrary:84:html` + `openlibrary:84:epub` com `download_url`; `/api/pages/openlibrary/openlibrary:84:html` → 133 páginas em ~1,2 s, sem `<script>`/`<iframe>`/`<style>`, sem cabeçalho/rodapé do Gutenberg e com o texto do livro começando pelo título e terminando antes da licença.
- O AniList ao vivo não pôde ser validado neste ambiente (`TLS handshake eof` no handshake `rustls` contra `graphql.anilist.co`); a query, o mapeamento de formatos e os filtros `anime`/`manga`/`book` estão cobertos por testes com servidor mock.
- **Servidor embutido**: validado em execução com um runner temporário que chamou `start_embedded_server(data_dir)`: retornou a porta dinâmica `50872`, criou `mythra.db` + `plugins/` no `data_dir`, respondeu `/api/health`, `/api/providers`, `/api/plugins`, persistiu progresso/favoritos no SQLite e serviu o proxy. O binário standalone `mythra_server` foi revalidado na porta `8787` usando o mesmo `server::build_router`.
- **Plugins ponta a ponta com o binário real**: instalação do `examples/sample_plugin.json` via `POST /api/plugins` pela UI, `GET /api/providers` passando a listar `sample-openlibrary` em `metadata`, `GET /api/search?q=alice&type=book` retornando 64 itens (32 do Open Library nativo + 32 do plugin, com `provider_id: "sample-openlibrary"` e capa `formats["image/jpeg"]` resolvida), alternância `PATCH` desregistrando/registrando o provedor em runtime e `DELETE` apagando `sample-openlibrary.json` e removendo o provedor do registro. A instalação por URL remota também foi exercitada pela UI com um manifesto servido em servidor HTTP local. O endpoint `details` do plugin contra o Open Library real sofreu um timeout de rede pontual neste ambiente (a mesma URL falhou em requisição direta); o mapeamento de detalhes está coberto pelos testes mock do runtime.
