//! Manifesto declarativo de plugins externos do Mythra.
//!
//! Um plugin é um arquivo JSON salvo em `./plugins/{id}.json`. Ele declara
//! capacidades (`metadata`, `video`, `reading`), headers padrão e um mapa de
//! endpoints (`search`, `details`, `episodes`, `streams`, `chapters`, `pages`)
//! com template de URL, método HTTP e regra de extração (`json_path` ou
//! `html_css`). O runtime em [`super::runtime`] interpreta este manifesto sem
//! recompilar o núcleo.
//!
//! ## Exemplo mínimo (JSONPath)
//!
//! ```json
//! {
//!   "id": "custom-hls-feed",
//!   "name": "Meu Feed HLS",
//!   "version": "1.0.0",
//!   "author": "Você",
//!   "description": "Feed público de vídeos.",
//!   "capabilities": ["metadata", "video"],
//!   "default_headers": { "Referer": "https://exemplo.com/" },
//!   "endpoints": {
//!     "search": {
//!       "url_template": "https://api.exemplo.com/search?q={query}",
//!       "method": "GET",
//!       "extractor": {
//!         "type": "json_path",
//!         "root_path": "/results",
//!         "fields": { "id": "id", "title": "title", "poster_url": "poster" }
//!       }
//!     }
//!   }
//! }
//! ```
//!
//! ## Campos semânticos aceitos em `fields`
//!
//! * `search` / `details`: `id`, `title` (obrigatórios), `synopsis`,
//!   `poster_url`, `banner_url`, `media_type` e `external_ids.<nome>`.
//! * `episodes`: `id` (obrigatório), `title`, `season`, `number`, `air_date`.
//! * `chapters`: `id` (obrigatório), `title`, `volume`, `number`, `scanlator`,
//!   `download_url`.
//! * `streams`: `url` (obrigatório), `quality`, `format` e `headers.<Nome>`.
//! * `pages`: `image_url` ou `content` (ao menos um), `index` e `headers.<Nome>`.
//!
//! Em `json_path`, os valores de `fields` são caminhos relativos a cada item:
//! chaves simples (`"title"`), caminhos com ponto (`"show.name"`,
//! `"items.0.id"`), `$.caminho` ou JSON Pointer (`"/formats/image~1jpeg"`).
//! `root_path` aceita `""`/`"/"` (raiz), JSON Pointer (`"/results"`) ou caminho
//! com ponto (`"data.results"`).
//!
//! Em `html_css`, `fields` mapeiam para [`AttributeRule`]: `{ "selector": "h3 a",
//! "attribute": "href" }`. Sem `attribute` (ou `"text"`) extrai o texto
//! normalizado do elemento; `"html"` extrai o HTML interno. O seletor do campo
//! pode casar com o próprio elemento do item ou com um descendente.

use std::collections::{HashMap, HashSet};

use regex::Regex;
use reqwest::header::{HeaderName, HeaderValue};
use scraper::Selector;
use serde::{Deserialize, Serialize};

use crate::error::{MythraError, Result};
use crate::models::MediaType;

/// Placeholders aceitos em `url_template` e `body_template`.
///
/// Além dos placeholders básicos (`query`, `id`, `unit_id`, `page`), o runtime
/// preenche IDs externos encadeados (`imdb_id`, `tmdb_id`, `ia_id`) e dados do
/// episódio (`season`, `episode`, `media_type`).
pub const ALLOWED_PLACEHOLDERS: [&str; 20] = [
    "query",
    "id",
    "media_id",
    "unit_id",
    "page",
    "imdb_id",
    "tmdb_id",
    "anilist_id",
    "ia_id",
    "season",
    "episode",
    "media_type",
    "base_url",
    "title",
    "alternative_titles",
    "year",
    "language",
    "lang",
    "language_iso",
    "language_name",
];

/// IDs canônicos aceitos em `requires_ids` de um manifesto.
pub const DIRECT_ID_PLACEHOLDERS: [&str; 3] = ["tmdb_id", "imdb_id", "anilist_id"];

/// Timeout padrão (em milissegundos) por espelho/endpoint antes de acionar o
/// próximo fallback. Pode ser sobrescrito por `min_timeout_ms`.
pub const DEFAULT_ENDPOINT_TIMEOUT_MS: u64 = 8_000;

/// IDs reservados aos provedores nativos — não podem ser usados por plugins.
pub const RESERVED_PLUGIN_IDS: [&str; 3] = ["anilist", "cinemeta", "mythra"];

/// Headers que um plugin não pode definir como padrão (hop-by-hop / gerenciados
/// pelo cliente HTTP).
pub const FORBIDDEN_DEFAULT_HEADERS: [&str; 9] = [
    "accept-encoding",
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Capacidade declarada por um plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginCapability {
    /// Metadados/catálogo. Aceita também o alias `catalog`.
    #[serde(alias = "catalog")]
    Metadata,
    /// Vídeo/stream. Aceita também o alias `stream`.
    #[serde(alias = "stream")]
    Video,
    /// Leitura. Aceita também o alias `reader`.
    #[serde(alias = "reader")]
    Reading,
}

impl PluginCapability {
    /// Representação em `snake_case`, igual à usada em JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Video => "video",
            Self::Reading => "reading",
        }
    }
}

/// Ação declarativa de um plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginAction {
    Search,
    Details,
    Episodes,
    Streams,
    Chapters,
    Pages,
}

impl PluginAction {
    /// Representação em `snake_case`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Details => "details",
            Self::Episodes => "episodes",
            Self::Streams => "streams",
            Self::Chapters => "chapters",
            Self::Pages => "pages",
        }
    }
}

/// Método HTTP aceito por um endpoint de plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    #[default]
    Get,
    Post,
}

/// Regra para extrair um campo de um elemento HTML via seletor CSS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributeRule {
    /// Seletor CSS aplicado ao elemento do item (pode casar com o próprio item)
    /// ou a um descendente.
    pub selector: String,
    /// Atributo a ler (`href`, `src`, `data-id`, ...). `None` ou `"text"` extrai
    /// o texto normalizado; `"html"` extrai o HTML interno.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
}

/// Regra declarativa de extração de dados de uma resposta HTTP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtractorRule {
    /// Extrai itens de JSON usando caminhos simples/JSON Pointer.
    JsonPath {
        /// Raiz dos itens: `""`/`"/"` para a resposta inteira, JSON Pointer
        /// (`"/results"`) ou caminho com ponto (`"data.results"`).
        #[serde(default)]
        root_path: String,
        /// Mapa `campo semântico -> caminho no objeto`. Valores também aceitam
        /// templates simples como `https://covers.example/{id}.jpg`.
        #[serde(default)]
        fields: HashMap<String, String>,
        /// Template opcional para montar `image_url` de cada item (ex.:
        /// `"{baseUrl}/data/{chapter.hash}/{item}"`). Os placeholders podem
        /// apontar para caminhos no documento raiz (`{baseUrl}`,
        /// `{chapter.hash}`) e `{item}` para o valor do item selecionado.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_url_template: Option<String>,
        /// Mapas opcionais de normalização de valores extraídos:
        /// `campo -> { valor_original: valor_normalizado }`. A chave `"*"`
        /// funciona como fallback para valores não listados.
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        value_maps: HashMap<String, HashMap<String, String>>,
    },
    /// Extrai itens de HTML usando seletores CSS (crate `scraper`).
    HtmlCss {
        /// Seletor CSS que identifica cada item repetível da resposta.
        item_selector: String,
        /// Mapa `campo semântico -> regra de seletor/atributo`.
        #[serde(default)]
        fields: HashMap<String, AttributeRule>,
        /// Template opcional para montar `image_url` a partir dos campos do
        /// registro e do documento raiz.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_url_template: Option<String>,
    },
    /// Extrai registros de texto/corpo bruto (HTML, JavaScript inline, JSON
    /// textual etc.) usando expressões regulares nomeadas ou numeradas.
    ///
    /// `fields` mapeia `campo semântico -> nome do grupo ou índice (1, 2, ...)`.
    /// Ideal para capturar URLs `.m3u8`/`.mp4` em scripts inline.
    Regex {
        pattern: String,
        #[serde(default)]
        fields: HashMap<String, String>,
    },
}

/// Configuração de um único endpoint declarativo (um espelho/fonte).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SingleEndpointSpec {
    /// URL com placeholders `{query}`, `{id}`, `{unit_id}`, `{page}`,
    /// `{imdb_id}`, `{tmdb_id}`, `{ia_id}`, `{season}`, `{episode}`,
    /// `{media_type}`.
    pub url_template: String,
    #[serde(default)]
    pub method: HttpMethod,
    /// Corpo opcional para `POST`, também com placeholders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_template: Option<String>,
    /// Timeout opcional (ms) para este espelho antes de tentar o próximo.
    /// Quando ausente, usa o timeout do bloco `fallbacks` ou 5000 ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_timeout_ms: Option<u64>,
    /// Headers específicos deste espelho, sobrepostos aos `default_headers`
    /// do manifesto também nas requisições de mídia/páginas (proxy).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    pub extractor: ExtractorRule,
}

/// Alias mantido para compatibilidade com o nome anterior do tipo.
pub type EndpointConfig = SingleEndpointSpec;

/// Bloco de fallbacks ordenados de um endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FallbackEndpointSpec {
    /// Espelhos/fontes em ordem de prioridade.
    pub fallbacks: Vec<SingleEndpointSpec>,
    /// Timeout opcional (ms) aplicado aos espelhos sem `min_timeout_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_timeout_ms: Option<u64>,
}

/// Configuração de um endpoint: aceita o formato único retrocompatível, o
/// objeto `{ "fallbacks": [...] }` ou diretamente um array ordenado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub enum EndpointSpec {
    Fallbacks(FallbackEndpointSpec),
    List(Vec<SingleEndpointSpec>),
    Single(SingleEndpointSpec),
}

impl EndpointSpec {
    /// Lista ordenada de espelhos/fontes efetivos.
    pub fn specs(&self) -> &[SingleEndpointSpec] {
        match self {
            Self::Single(spec) => std::slice::from_ref(spec),
            Self::List(specs) => specs,
            Self::Fallbacks(block) => &block.fallbacks,
        }
    }

    /// Timeout padrão definido no bloco de fallbacks, quando existir.
    pub fn default_timeout_ms(&self) -> Option<u64> {
        match self {
            Self::Fallbacks(block) => block.min_timeout_ms,
            Self::List(_) | Self::Single(_) => None,
        }
    }

    /// `true` quando este endpoint declara uma cadeia de fallbacks com mais de
    /// uma fonte ou o bloco explícito `fallbacks`.
    pub fn is_fallback_chain(&self) -> bool {
        !matches!(self, Self::Single(_))
    }
}

fn default_true() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Status de validação técnica real de um espelho/sub-provedor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    /// Teste real ponta a ponta concluído com sucesso.
    Validated,
    /// Ainda não validado (estado inicial de um espelho novo/importado).
    #[default]
    Pending,
    /// O último teste real falhou; consulte `last_error`.
    Failed,
}

impl ValidationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validated => "validated",
            Self::Pending => "pending",
            Self::Failed => "failed",
        }
    }
}

/// Extrator genérico inicial para espelhos adicionados rapidamente pela UI.
pub fn default_extractor_for_action(action: PluginAction) -> ExtractorRule {
    let pairs: &[(&str, &str)] = match action {
        PluginAction::Streams => &[("url", "url"), ("quality", "quality"), ("format", "format")],
        PluginAction::Pages => &[
            ("image_url", "image_url"),
            ("content", "content"),
            ("index", "index"),
        ],
        PluginAction::Search | PluginAction::Details => &[
            ("id", "id"),
            ("title", "title"),
            ("synopsis", "overview"),
            ("poster_url", "poster"),
        ],
        PluginAction::Episodes => &[
            ("id", "id"),
            ("title", "title"),
            ("season", "season"),
            ("number", "number"),
        ],
        PluginAction::Chapters => &[("id", "id"), ("title", "title"), ("number", "number")],
    };
    let fields = pairs
        .iter()
        .map(|(field, path)| ((*field).to_owned(), (*path).to_owned()))
        .collect();
    ExtractorRule::JsonPath {
        root_path: String::new(),
        fields,
        image_url_template: None,
        value_maps: HashMap::new(),
    }
}

/// Modo de resolução de um espelho de vídeo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MirrorMode {
    /// Comportamento padrão: extrai mídia direta (HLS/MP4/iframe/scripts).
    #[default]
    Auto,
    /// Player HTML/embed: tenta sniffer direto e retorna fallback `kind: embed`.
    Embed,
    /// Resposta Stremio (Torrentio): converte `infoHash` em `kind: magnet`.
    Stremio,
}

/// Sub-provedor/espelho granular de uma extensão.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MirrorConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: MirrorMode,
    /// Permite ao player renderizar o iframe sem `sandbox` (players que
    /// bloqueiam frames sandboxed, ex.: AutoEmbed).
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_unsandboxed: bool,
    #[serde(default)]
    pub validation_status: ValidationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_validated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_types: Vec<MediaType>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// Ação alvo de `url_template` genérico (padrão: `streams`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<PluginAction>,
    /// Template principal/editável (ex.: stream para vídeo ou páginas para leitura).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_template: Option<String>,
    /// Atalho explícito para o template de streams de vídeo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_url_template: Option<String>,
    /// Endpoints completos deste espelho (search/details/episodes/streams/...).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub endpoints: HashMap<PluginAction, EndpointSpec>,
    /// `true` quando foi adicionado pelo usuário pela API/UI.
    #[serde(default, skip_serializing_if = "is_false")]
    pub custom: bool,
    /// Observação operacional (ex.: explicação de por que um espelho está OFF).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl MirrorConfig {
    /// `true` se o espelho aceita o tipo de mídia do nicho (vazio = todos).
    pub fn supports_media_type(&self, media_type: Option<MediaType>) -> bool {
        match media_type {
            None => true,
            Some(requested) => self.media_types.is_empty() || self.media_types.contains(&requested),
        }
    }

    /// Ação primária do espelho (usada na validação e edição de URL).
    pub fn primary_action(&self) -> Option<PluginAction> {
        [
            PluginAction::Streams,
            PluginAction::Pages,
            PluginAction::Chapters,
            PluginAction::Search,
            PluginAction::Details,
            PluginAction::Episodes,
        ]
        .into_iter()
        .find(|action| self.declares_action(*action))
    }

    /// `true` quando o espelho declara configuração para a ação informada.
    pub fn declares_action(&self, action: PluginAction) -> bool {
        if self.endpoints.contains_key(&action) {
            return true;
        }
        if action == PluginAction::Streams && self.stream_url_template.is_some() {
            return true;
        }
        self.endpoints.is_empty()
            && self.url_template.is_some()
            && self.action.unwrap_or(PluginAction::Streams) == action
    }

    /// Especificações efetivas do espelho para uma ação (incluindo templates
    /// genéricos sintetizados quando o espelho foi adicionado só com URL).
    pub fn specs_for(&self, action: PluginAction) -> Vec<SingleEndpointSpec> {
        if let Some(endpoint) = self.endpoints.get(&action) {
            return endpoint.specs().to_vec();
        }
        if action == PluginAction::Streams {
            if let Some(template) = &self.stream_url_template {
                return vec![SingleEndpointSpec {
                    url_template: template.clone(),
                    method: HttpMethod::Get,
                    body_template: None,
                    min_timeout_ms: None,
                    headers: HashMap::new(),
                    extractor: default_extractor_for_action(action),
                }];
            }
        }
        if self.endpoints.is_empty() && self.action.unwrap_or(PluginAction::Streams) == action {
            if let Some(template) = &self.url_template {
                return vec![SingleEndpointSpec {
                    url_template: template.clone(),
                    method: HttpMethod::Get,
                    body_template: None,
                    min_timeout_ms: None,
                    headers: HashMap::new(),
                    extractor: default_extractor_for_action(action),
                }];
            }
        }
        Vec::new()
    }
}

/// Manifesto completo de um plugin externo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// Capacidades habilitadas: `metadata`/`catalog`, `video`/`stream`,
    /// `reading`/`reader`.
    pub capabilities: Vec<PluginCapability>,
    /// Tipo padrão quando o campo `media_type` não é extraído (opcional).
    /// Sem ele, o runtime usa `book` para plugins só de leitura e `movie` para
    /// os demais.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_media_type: Option<MediaType>,
    /// Tipos de mídia suportados pelo plugin (restringe `supports()` e a
    /// filtragem na busca/resolução). Vazio significa todos.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_types: Vec<MediaType>,
    /// IDs canônicos que o plugin usa para resolução direta (ex.:
    /// `["tmdb_id", "imdb_id"]`). Quando presente, o runtime/registro pode
    /// montar streams/páginas sem executar busca textual na extensão.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_ids: Vec<String>,
    /// URL base opcional usada para resolver `url_template` relativos
    /// (`"/search?q={query}"`) e como `Referer`/`Origin` padrão quando não
    /// declarados explicitamente nos headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Headers injetados nas requisições do plugin e herdados por streams e
    /// páginas (para chegarem ao `/proxy`). Aceita também a chave `headers`.
    #[serde(default, alias = "headers", skip_serializing_if = "HashMap::is_empty")]
    pub default_headers: HashMap<String, String>,
    /// Sub-provedores/espelhos granulares com estado individual (on/off,
    /// validação, headers e templates). Quando vazio, o runtime usa o formato
    /// legado de `endpoints` com fallbacks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<MirrorConfig>,
    /// Mapa de ações declarativas (formato legado/fallback).
    #[serde(default)]
    pub endpoints: HashMap<PluginAction, EndpointSpec>,
}

impl PluginManifest {
    /// Faz parse do JSON e valida o schema.
    pub fn from_json(json: &str) -> Result<Self> {
        let manifest: Self = serde_json::from_str(json).map_err(|error| {
            MythraError::InvalidInput(format!("manifesto de plugin JSON inválido: {error}"))
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Serializa o manifesto em JSON indentado (usado ao salvar em `plugins/`).
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|error| {
            MythraError::InvalidInput(format!("não foi possível serializar o manifesto: {error}"))
        })
    }

    /// `true` se a capacidade foi declarada.
    pub fn has_capability(&self, capability: PluginCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Tipo de mídia usado quando o campo `media_type` não é extraído.
    pub fn fallback_media_type(&self) -> MediaType {
        if let Some(media_type) = self.default_media_type {
            return media_type;
        }
        if self.media_types.len() == 1 {
            return self.media_types[0];
        }
        if self.has_capability(PluginCapability::Reading)
            && !self.has_capability(PluginCapability::Video)
        {
            MediaType::Book
        } else {
            MediaType::Movie
        }
    }

    /// `true` se o plugin declara suporte ao tipo de mídia (vazio = todos).
    pub fn supports_media_type(&self, media_type: Option<MediaType>) -> bool {
        match media_type {
            None => true,
            Some(requested) => self.media_types.is_empty() || self.media_types.contains(&requested),
        }
    }

    /// Placeholders canônicos usados pelos templates de `streams` (vídeo) ou
    /// `pages`/`chapters` (leitura), considerando também `requires_ids`.
    pub fn direct_id_placeholders(&self, action: PluginAction) -> Vec<&'static str> {
        let mut templates: Vec<String> = Vec::new();
        if self
            .mirrors
            .iter()
            .any(|mirror| mirror.declares_action(action))
        {
            for mirror in &self.mirrors {
                for spec in mirror.specs_for(action) {
                    templates.push(spec.url_template);
                }
            }
        } else if let Some(endpoint) = self.endpoints.get(&action) {
            templates.extend(
                endpoint
                    .specs()
                    .iter()
                    .map(|spec| spec.url_template.clone()),
            );
        }
        let mut result = Vec::new();
        for placeholder in DIRECT_ID_PLACEHOLDERS {
            let declared = self
                .requires_ids
                .iter()
                .any(|required| required.trim().eq_ignore_ascii_case(placeholder));
            let needle = format!("{{{placeholder}}}");
            let used_in_template = templates.iter().any(|template| template.contains(&needle));
            if declared || used_in_template {
                result.push(placeholder);
            }
        }
        result
    }

    /// Materializa `mirrors` a partir do formato legado de `endpoints` quando
    /// o manifesto ainda não os declara. Agrupa espelhos por host derivado da
    /// URL (ex.: `superflixapi.boats` → `superflixapi`, `api.tvmaze.com` →
    /// `tvmaze`) para permitir toggle/validação individuais retroativamente.
    pub fn materialize_legacy_mirrors(&mut self) -> bool {
        if !self.mirrors.is_empty() || self.endpoints.is_empty() {
            return false;
        }
        let actions = [
            PluginAction::Search,
            PluginAction::Details,
            PluginAction::Episodes,
            PluginAction::Streams,
            PluginAction::Chapters,
            PluginAction::Pages,
        ];
        let mut order: Vec<String> = Vec::new();
        let mut grouped: HashMap<String, MirrorConfig> = HashMap::new();
        for action in actions {
            let Some(endpoint) = self.endpoints.get(&action) else {
                continue;
            };
            for spec in endpoint.specs() {
                let id = derive_mirror_id_from_url(&spec.url_template);
                if !grouped.contains_key(&id) {
                    order.push(id.clone());
                    grouped.insert(
                        id.clone(),
                        MirrorConfig {
                            id: id.clone(),
                            name: id.replace('-', " "),
                            enabled: true,
                            validation_status: ValidationStatus::Pending,
                            last_validated_at: None,
                            last_error: None,
                            media_types: self.media_types.clone(),
                            headers: HashMap::new(),
                            action: None,
                            url_template: None,
                            stream_url_template: None,
                            endpoints: HashMap::new(),
                            custom: false,
                            mode: MirrorMode::Auto,
                            allow_unsandboxed: false,
                            note: None,
                        },
                    );
                }
                let Some(mirror) = grouped.get_mut(&id) else {
                    continue;
                };
                if mirror.url_template.is_none() {
                    mirror.url_template = Some(spec.url_template.clone());
                }
                if action == PluginAction::Streams && mirror.stream_url_template.is_none() {
                    mirror.stream_url_template = Some(spec.url_template.clone());
                }
                match mirror
                    .endpoints
                    .entry(action)
                    .or_insert_with(|| EndpointSpec::List(Vec::new()))
                {
                    EndpointSpec::List(specs) => specs.push(spec.clone()),
                    EndpointSpec::Single(previous) => {
                        let previous = previous.clone();
                        *mirror
                            .endpoints
                            .get_mut(&action)
                            .expect("endpoint recém-inserido") =
                            EndpointSpec::List(vec![previous, spec.clone()]);
                    }
                    EndpointSpec::Fallbacks(block) => block.fallbacks.push(spec.clone()),
                }
            }
        }
        self.mirrors = order
            .into_iter()
            .filter_map(|id| grouped.remove(&id))
            .collect();
        !self.mirrors.is_empty()
    }

    /// Valida ID, capacidades, endpoints, placeholders, extratores, campos
    /// semânticos e headers padrão. Retorna mensagens claras para a UI.
    pub fn validate(&self) -> Result<()> {
        validate_plugin_id(&self.id)?;
        if is_reserved_plugin_id(&self.id) {
            return Err(MythraError::InvalidInput(format!(
                "o id '{}' é reservado a um provedor nativo; escolha outro id para o plugin",
                self.id
            )));
        }
        if self.name.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "o campo 'name' do plugin não pode ser vazio".to_owned(),
            ));
        }
        if self.version.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "o campo 'version' do plugin não pode ser vazio".to_owned(),
            ));
        }
        if self.capabilities.is_empty() {
            return Err(MythraError::InvalidInput(
                "o plugin deve declarar ao menos uma capacidade (metadata, video ou reading)"
                    .to_owned(),
            ));
        }

        let mut seen_capabilities = HashSet::new();
        for capability in &self.capabilities {
            if !seen_capabilities.insert(*capability) {
                return Err(MythraError::InvalidInput(format!(
                    "capacidade '{}' declarada mais de uma vez",
                    capability.as_str()
                )));
            }
        }

        if self.endpoints.is_empty() && self.mirrors.is_empty() {
            return Err(MythraError::InvalidInput(
                "o plugin deve declarar ao menos um endpoint ou espelho".to_owned(),
            ));
        }

        let mut required_actions = Vec::new();
        if self.has_capability(PluginCapability::Metadata) {
            required_actions.push(PluginAction::Search);
            required_actions.push(PluginAction::Details);
        }
        if self.has_capability(PluginCapability::Video) {
            required_actions.push(PluginAction::Streams);
            // Plugins de vídeo com resolução direta por IDs canônicos recebem
            // os episódios do catálogo (TMDB) e não precisam de busca própria.
            if self.requires_ids.is_empty() {
                required_actions.push(PluginAction::Episodes);
            }
        }
        if self.has_capability(PluginCapability::Reading) {
            required_actions.push(PluginAction::Chapters);
            required_actions.push(PluginAction::Pages);
        }
        for action in required_actions {
            let declared = self.endpoints.contains_key(&action)
                || self
                    .mirrors
                    .iter()
                    .any(|mirror| mirror.declares_action(action));
            if !declared {
                return Err(MythraError::InvalidInput(format!(
                    "o endpoint obrigatório '{}' não foi declarado para as capacidades do plugin",
                    action.as_str()
                )));
            }
        }

        for required in &self.requires_ids {
            let normalized = required.trim().to_ascii_lowercase();
            if !DIRECT_ID_PLACEHOLDERS.contains(&normalized.as_str()) {
                return Err(MythraError::InvalidInput(format!(
                    "requires_ids contém '{}' inválido; valores aceitos: {}",
                    required,
                    DIRECT_ID_PLACEHOLDERS.join(", ")
                )));
            }
        }

        validate_default_headers(&self.default_headers)?;
        validate_base_url(self.base_url.as_deref())?;

        for (action, endpoint) in &self.endpoints {
            let specs = endpoint.specs();
            if specs.is_empty() {
                return Err(MythraError::InvalidInput(format!(
                    "endpoint '{}': 'fallbacks' deve conter ao menos um espelho",
                    action.as_str()
                )));
            }
            if let Some(timeout_ms) = endpoint.default_timeout_ms() {
                validate_timeout_ms(timeout_ms, *action, None)?;
            }

            for (index, spec) in specs.iter().enumerate() {
                let mirror_suffix = if specs.len() > 1 { Some(index) } else { None };
                if let Some(timeout_ms) = spec.min_timeout_ms {
                    validate_timeout_ms(timeout_ms, *action, mirror_suffix)?;
                }
                validate_default_headers(&spec.headers)?;
                validate_url_template(&spec.url_template, *action, self.base_url.as_deref())?;

                if let Some(body_template) = &spec.body_template {
                    validate_body_placeholders(
                        body_template,
                        &format!("endpoint '{}': body_template", action.as_str()),
                    )?;
                }

                match &spec.extractor {
                    ExtractorRule::JsonPath {
                        fields,
                        image_url_template,
                        value_maps,
                        ..
                    } => {
                        if let Some(template) = image_url_template {
                            validate_record_template(
                                template,
                                &format!("endpoint '{}': image_url_template", action.as_str()),
                            )?;
                        }
                        for (field, value) in fields {
                            if value.contains('{') || value.contains('}') {
                                validate_record_template(
                                    value,
                                    &format!("endpoint '{}', campo '{field}'", action.as_str()),
                                )?;
                            }
                        }
                        for field in value_maps.keys() {
                            validate_semantic_field(*action, field)?;
                        }
                        validate_fields(
                            *action,
                            fields.keys().map(String::as_str),
                            "json_path",
                            image_url_template.is_some(),
                        )?;
                    }
                    ExtractorRule::HtmlCss {
                        item_selector,
                        fields,
                        image_url_template,
                    } => {
                        if let Some(template) = image_url_template {
                            validate_record_template(
                                template,
                                &format!("endpoint '{}': image_url_template", action.as_str()),
                            )?;
                        }
                        if item_selector.trim().is_empty() {
                            return Err(MythraError::InvalidInput(format!(
                                "endpoint '{}': 'item_selector' não pode ser vazio",
                                action.as_str()
                            )));
                        }
                        Selector::parse(item_selector).map_err(|error| {
                            MythraError::InvalidInput(format!(
                                "endpoint '{}': seletor CSS de item inválido '{item_selector}': {error:?}",
                                action.as_str()
                            ))
                        })?;

                        for (field, rule) in fields {
                            if rule.selector.trim().is_empty() {
                                return Err(MythraError::InvalidInput(format!(
                                    "endpoint '{}', campo '{field}': seletor CSS vazio",
                                    action.as_str()
                                )));
                            }
                            Selector::parse(&rule.selector).map_err(|error| {
                                MythraError::InvalidInput(format!(
                                    "endpoint '{}', campo '{field}': seletor CSS inválido '{}': {error:?}",
                                    action.as_str(),
                                    rule.selector
                                ))
                            })?;

                            if let Some(attribute) = &rule.attribute {
                                if attribute.trim().is_empty()
                                    || attribute
                                        .chars()
                                        .any(|c| c.is_whitespace() || c.is_control())
                                {
                                    return Err(MythraError::InvalidInput(format!(
                                        "endpoint '{}', campo '{field}': atributo HTML inválido '{attribute}'",
                                        action.as_str()
                                    )));
                                }
                            }
                        }

                        validate_fields(
                            *action,
                            fields.keys().map(String::as_str),
                            "html_css",
                            image_url_template.is_some(),
                        )?;
                    }
                    ExtractorRule::Regex { pattern, fields } => {
                        if pattern.trim().is_empty() {
                            return Err(MythraError::InvalidInput(format!(
                                "endpoint '{}': 'pattern' do extrator regex não pode ser vazio",
                                action.as_str()
                            )));
                        }
                        let regex = Regex::new(pattern).map_err(|error| {
                            MythraError::InvalidInput(format!(
                                "endpoint '{}': regex inválido '{pattern}': {error}",
                                action.as_str()
                            ))
                        })?;
                        let capture_names: HashSet<&str> =
                            regex.capture_names().flatten().collect();
                        let capture_count = regex.captures_len();
                        for (field, group) in fields {
                            let group = group.trim();
                            if group.is_empty() {
                                return Err(MythraError::InvalidInput(format!(
                                    "endpoint '{}', campo '{field}': grupo de captura do regex vazio",
                                    action.as_str()
                                )));
                            }
                            if let Ok(index) = group.parse::<usize>() {
                                if index == 0 || index >= capture_count {
                                    return Err(MythraError::InvalidInput(format!(
                                        "endpoint '{}', campo '{field}': grupo numérico '{group}' fora do intervalo do regex",
                                        action.as_str()
                                    )));
                                }
                            } else if !capture_names.contains(group) {
                                return Err(MythraError::InvalidInput(format!(
                                    "endpoint '{}', campo '{field}': grupo nomeado '{group}' não existe no regex",
                                    action.as_str()
                                )));
                            }
                        }
                        validate_fields(
                            *action,
                            fields.keys().map(String::as_str),
                            "regex",
                            false,
                        )?;
                    }
                }
            }
        }

        let mut seen_mirrors: HashSet<String> = HashSet::new();
        for mirror in &self.mirrors {
            validate_mirror_id(&mirror.id).map_err(|message| {
                MythraError::InvalidInput(format!("espelho '{}': {message}", mirror.id))
            })?;
            if !seen_mirrors.insert(mirror.id.clone()) {
                return Err(MythraError::InvalidInput(format!(
                    "id de espelho duplicado '{}'",
                    mirror.id
                )));
            }
            if mirror.name.trim().is_empty() {
                return Err(MythraError::InvalidInput(format!(
                    "espelho '{}': 'name' não pode ser vazio",
                    mirror.id
                )));
            }
            for media_type in &mirror.media_types {
                if !self.media_types.is_empty() && !self.media_types.contains(media_type) {
                    return Err(MythraError::InvalidInput(format!(
                        "espelho '{}': media_type '{media_type}' não é suportado pelo plugin",
                        mirror.id
                    )));
                }
            }
            validate_default_headers(&mirror.headers)?;
            if mirror.endpoints.is_empty()
                && mirror.url_template.is_none()
                && mirror.stream_url_template.is_none()
            {
                return Err(MythraError::InvalidInput(format!(
                    "espelho '{}': informe endpoint, url_template ou stream_url_template",
                    mirror.id
                )));
            }
            if let Some(template) = &mirror.stream_url_template {
                validate_url_template(template, PluginAction::Streams, self.base_url.as_deref())?;
            }
            if let Some(template) = &mirror.url_template {
                let action = mirror.action.unwrap_or(PluginAction::Streams);
                validate_url_template(template, action, self.base_url.as_deref())?;
            }
            // Valida cada endpoint do espelho reutilizando a validação completa
            // do manifesto em uma cópia temporária sem mirrors.
            for (action, endpoint) in &mirror.endpoints {
                let mut probe = self.clone();
                probe.mirrors.clear();
                probe.endpoints.clear();
                for fallback_action in [
                    PluginAction::Search,
                    PluginAction::Details,
                    PluginAction::Episodes,
                    PluginAction::Streams,
                    PluginAction::Chapters,
                    PluginAction::Pages,
                ] {
                    if let Some(existing) = self.endpoints.get(&fallback_action) {
                        probe.endpoints.insert(fallback_action, existing.clone());
                    } else if let Some(other) = self
                        .mirrors
                        .iter()
                        .find_map(|m| m.endpoints.get(&fallback_action))
                    {
                        probe.endpoints.insert(fallback_action, other.clone());
                    }
                }
                probe.endpoints.insert(*action, endpoint.clone());
                probe.validate()?;
            }
        }

        Ok(())
    }
}

fn derive_mirror_id_from_url(url_template: &str) -> String {
    let after_scheme = url_template
        .split("://")
        .nth(1)
        .unwrap_or(url_template)
        .trim();
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("mirror");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let authority = authority.trim();
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => (host, Some(port)),
        _ => (authority, None),
    };
    let lower_host = host.to_ascii_lowercase();
    if lower_host.starts_with("127.") || lower_host == "localhost" {
        let suffix = port.unwrap_or("local");
        return format!("local-{suffix}");
    }
    let stripped = lower_host
        .trim_start_matches("www.")
        .trim_start_matches("api.")
        .trim_start_matches("m.");
    let label = stripped.split('.').next().unwrap_or(stripped);
    let cleaned: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        "mirror".to_owned()
    } else {
        cleaned
    }
}

fn validate_mirror_id(id: &str) -> std::result::Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("id deve ter entre 1 e 64 caracteres".to_owned());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(format!(
            "id inválido '{id}': use apenas letras minúsculas, números, '-' e '_'"
        ));
    }
    if !id
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return Err(format!(
            "id inválido '{id}': deve começar com letra minúscula ou número"
        ));
    }
    Ok(())
}

/// Valida a sintaxe do ID de plugin (sem consultar a lista de reservados).
pub fn validate_plugin_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(MythraError::InvalidInput(
            "o id do plugin deve ter entre 1 e 64 caracteres".to_owned(),
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(MythraError::InvalidInput(format!(
            "id de plugin inválido '{id}': use apenas letras minúsculas, números, '-' e '_'"
        )));
    }
    if !id
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return Err(MythraError::InvalidInput(format!(
            "id de plugin inválido '{id}': deve começar com letra minúscula ou número"
        )));
    }
    Ok(())
}

/// `true` se o ID pertence a um provedor nativo reservado.
pub fn is_reserved_plugin_id(id: &str) -> bool {
    RESERVED_PLUGIN_IDS.contains(&id)
}

/// Valida os headers padrão do manifesto.
pub fn validate_default_headers(headers: &HashMap<String, String>) -> Result<()> {
    for (name, value) in headers {
        if name.trim() != name || name.is_empty() {
            return Err(MythraError::InvalidInput(format!(
                "nome de header padrão inválido '{}': não pode ser vazio nem conter espaços nas pontas",
                name
            )));
        }
        validate_header_name(name).map_err(|message| {
            MythraError::InvalidInput(format!("header padrão '{name}': {message}"))
        })?;
        HeaderValue::from_str(value).map_err(|error| {
            MythraError::InvalidInput(format!(
                "valor inválido para o header padrão '{name}': {error}"
            ))
        })?;
    }
    Ok(())
}

/// Valida um nome de header que o plugin pretende definir (padrão ou `headers.*`).
pub fn validate_header_name(name: &str) -> std::result::Result<HeaderName, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("nome vazio".to_owned());
    }
    let header_name = HeaderName::from_bytes(trimmed.as_bytes())
        .map_err(|error| format!("nome inválido: {error}"))?;
    if FORBIDDEN_DEFAULT_HEADERS.contains(&header_name.as_str()) {
        return Err(format!(
            "o header '{}' é gerenciado pelo cliente HTTP e não pode ser definido pelo plugin",
            header_name.as_str()
        ));
    }
    Ok(header_name)
}

fn validate_timeout_ms(
    timeout_ms: u64,
    action: PluginAction,
    mirror_index: Option<usize>,
) -> Result<()> {
    if timeout_ms == 0 {
        let mirror = mirror_index
            .map(|index| format!(" (fallbacks[{index}])"))
            .unwrap_or_default();
        return Err(MythraError::InvalidInput(format!(
            "endpoint '{}'{mirror}: 'min_timeout_ms' deve ser maior que zero",
            action.as_str()
        )));
    }
    Ok(())
}

/// Valida um template de campo/`image_url_template` com placeholders `{nome}`.
/// Aceita nomes com letras, números, `_`, `.` e `-` (ex.: `chapter.hash`).
fn validate_record_template(template: &str, context: &str) -> Result<()> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err(MythraError::InvalidInput(format!(
            "{context}: template não pode ser vazio"
        )));
    }
    let mut cursor = 0usize;
    while let Some(relative_open) = trimmed[cursor..].find('{') {
        let open = cursor + relative_open;
        let Some(relative_close) = trimmed[open + 1..].find('}') else {
            return Err(MythraError::InvalidInput(format!(
                "{context}: placeholder aberto sem '}}'"
            )));
        };
        let close = open + 1 + relative_close;
        let name = &trimmed[open + 1..close];
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            return Err(MythraError::InvalidInput(format!(
                "{context}: placeholder inválido '{{{name}}}'"
            )));
        }
        cursor = close + 1;
    }
    let remaining = &trimmed[cursor..];
    if remaining.contains('{') || remaining.contains('}') {
        return Err(MythraError::InvalidInput(format!(
            "{context}: chave '{{' ou '}}' sem placeholder válido"
        )));
    }
    Ok(())
}

fn validate_base_url(base_url: Option<&str>) -> Result<()> {
    let Some(raw) = base_url else {
        return Ok(());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MythraError::InvalidInput(
            "'base_url' não pode ser vazio".to_owned(),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|error| {
        MythraError::InvalidInput(format!("'base_url' inválida '{trimmed}': {error}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(MythraError::InvalidInput(format!(
            "'base_url' deve usar http/https e ter um host: '{trimmed}'"
        )));
    }
    Ok(())
}

fn validate_url_template(
    template: &str,
    action: PluginAction,
    base_url: Option<&str>,
) -> Result<()> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err(MythraError::InvalidInput(format!(
            "endpoint '{}': 'url_template' não pode ser vazio",
            action.as_str()
        )));
    }
    let lowered = trimmed.to_ascii_lowercase();
    let starts_absolute = lowered.starts_with("http://") || lowered.starts_with("https://");
    let starts_base_placeholder = lowered.starts_with("{base_url}");
    if lowered.contains("://") && !starts_absolute && !starts_base_placeholder {
        return Err(MythraError::InvalidInput(format!(
            "endpoint '{}': 'url_template' com esquema não suportado; use http:// ou https://",
            action.as_str()
        )));
    }
    if !starts_absolute && !starts_base_placeholder && base_url.is_none() {
        return Err(MythraError::InvalidInput(format!(
            "endpoint '{}': 'url_template' deve começar com http://, https:// ou {{{{base_url}}}} (ou declare 'base_url' no manifesto para templates relativos)",
            action.as_str()
        )));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(MythraError::InvalidInput(format!(
            "endpoint '{}': 'url_template' não pode conter espaços em branco (codifique-os)",
            action.as_str()
        )));
    }
    validate_placeholders(
        trimmed,
        &format!("endpoint '{}': url_template", action.as_str()),
    )
}

fn validate_placeholders(template: &str, context: &str) -> Result<()> {
    let mut stripped = String::with_capacity(template.len());
    let mut cursor = 0usize;

    while let Some(relative_open) = template[cursor..].find('{') {
        let open = cursor + relative_open;
        stripped.push_str(&template[cursor..open]);

        let Some(relative_close) = template[open + 1..].find('}') else {
            return Err(MythraError::InvalidInput(format!(
                "{context}: placeholder aberto sem '}}'"
            )));
        };
        let close = open + 1 + relative_close;
        let name = &template[open + 1..close];

        if !ALLOWED_PLACEHOLDERS.contains(&name) {
            return Err(MythraError::InvalidInput(format!(
                "{context}: placeholder '{{{name}}}' desconhecido; use apenas {}",
                ALLOWED_PLACEHOLDERS
                    .iter()
                    .map(|placeholder| format!("{{{placeholder}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }

        cursor = close + 1;
    }

    stripped.push_str(&template[cursor..]);
    if stripped.contains('{') || stripped.contains('}') {
        return Err(MythraError::InvalidInput(format!(
            "{context}: chave '{{' ou '}}' sem placeholder válido"
        )));
    }

    Ok(())
}

/// Valida placeholders em um `body_template`.
///
/// Diferente de `url_template`, o corpo pode ser um objeto JSON com chaves
/// literais (`{"q":"{query}"}`). Por isso apenas sequências `{nome}` formadas
/// por letras/números/underscore são tratadas como placeholders; chaves de
/// objeto JSON são ignoradas.
fn validate_body_placeholders(template: &str, context: &str) -> Result<()> {
    let mut cursor = 0usize;

    while let Some(relative_open) = template[cursor..].find('{') {
        let open = cursor + relative_open;
        let Some(relative_close) = template[open + 1..].find('}') else {
            // Chave literal de JSON sem fechamento: o runtime/parser lidará com
            // o corpo; não é um placeholder de tamanho fixo.
            break;
        };
        let close = open + 1 + relative_close;
        let candidate = &template[open + 1..close];

        let looks_like_placeholder = !candidate.is_empty()
            && candidate
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_');

        if looks_like_placeholder {
            if !ALLOWED_PLACEHOLDERS.contains(&candidate) {
                return Err(MythraError::InvalidInput(format!(
                    "{context}: placeholder '{{{candidate}}}' desconhecido; use apenas {}",
                    ALLOWED_PLACEHOLDERS
                        .iter()
                        .map(|placeholder| format!("{{{placeholder}}}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            cursor = close + 1;
        } else {
            // Era uma chave literal de JSON (ex.: `{"q":"{query}"}`): avança
            // apenas um caractere para continuar encontrando placeholders
            // aninhados no restante do objeto.
            cursor = open + 1;
        }
    }

    Ok(())
}

fn validate_fields<'a>(
    action: PluginAction,
    keys: impl Iterator<Item = &'a str>,
    extractor: &str,
    has_image_url_template: bool,
) -> Result<()> {
    let mut present = HashSet::new();

    for key in keys {
        validate_semantic_field(action, key)?;
        present.insert(key);
    }

    let has = |field: &str| present.contains(field);

    match action {
        PluginAction::Search | PluginAction::Details => {
            if !has("id") || !has("title") {
                return Err(MythraError::InvalidInput(format!(
                    "endpoint '{}' ({extractor}): os campos 'id' e 'title' são obrigatórios",
                    action.as_str()
                )));
            }
        }
        PluginAction::Episodes | PluginAction::Chapters => {
            if !has("id") {
                return Err(MythraError::InvalidInput(format!(
                    "endpoint '{}' ({extractor}): o campo 'id' é obrigatório",
                    action.as_str()
                )));
            }
        }
        PluginAction::Streams => {
            if !has("url") {
                return Err(MythraError::InvalidInput(format!(
                    "endpoint 'streams' ({extractor}): o campo 'url' é obrigatório"
                )));
            }
        }
        PluginAction::Pages => {
            if !has("image_url") && !has("content") && !has_image_url_template {
                return Err(MythraError::InvalidInput(format!(
                    "endpoint 'pages' ({extractor}): informe ao menos 'image_url', 'content' ou 'image_url_template'"
                )));
            }
        }
    }

    Ok(())
}

fn validate_semantic_field(action: PluginAction, key: &str) -> Result<()> {
    let action_name = action.as_str();

    if let Some(external_id_name) = key.strip_prefix("external_ids.") {
        if matches!(action, PluginAction::Search | PluginAction::Details)
            && !external_id_name.is_empty()
            && external_id_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Ok(());
        }
        return Err(MythraError::InvalidInput(format!(
            "endpoint '{action_name}': campo '{key}' inválido; use 'external_ids.<nome>' apenas em search/details"
        )));
    }

    if let Some(header_name) = key.strip_prefix("headers.") {
        if !matches!(action, PluginAction::Streams | PluginAction::Pages) {
            return Err(MythraError::InvalidInput(format!(
                "endpoint '{action_name}': campo '{key}' inválido; 'headers.<Nome>' só é aceito em streams/pages"
            )));
        }
        validate_header_name(header_name).map_err(|message| {
            MythraError::InvalidInput(format!(
                "endpoint '{action_name}', campo '{key}': {message}"
            ))
        })?;
        return Ok(());
    }

    let allowed: &[&str] = match action {
        PluginAction::Search | PluginAction::Details => &[
            "id",
            "title",
            "synopsis",
            "poster_url",
            "banner_url",
            "media_type",
            "alternative_titles",
            "year",
            "language",
        ],
        PluginAction::Episodes => &["id", "title", "season", "number", "air_date"],
        PluginAction::Chapters => &[
            "id",
            "title",
            "volume",
            "number",
            "scanlator",
            "download_url",
            "language",
        ],
        PluginAction::Streams => &["url", "quality", "format"],
        PluginAction::Pages => &["image_url", "content", "index"],
    };

    if allowed.contains(&key) {
        Ok(())
    } else {
        Err(MythraError::InvalidInput(format!(
            "endpoint '{action_name}': campo '{key}' não é suportado; campos aceitos: {}",
            allowed.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_json() -> String {
        serde_json::json!({
            "id": "custom-hls-feed",
            "name": "Custom HLS Feed",
            "version": "1.0.0",
            "author": "Mythra",
            "description": "Feed de exemplo",
            "capabilities": ["metadata", "video"],
            "default_headers": { "Referer": "https://example.com/" },
            "endpoints": {
                "search": {
                    "url_template": "https://api.example.com/search?q={query}",
                    "method": "GET",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/results",
                        "fields": { "id": "id", "title": "title", "poster_url": "poster" }
                    }
                },
                "details": {
                    "url_template": "https://api.example.com/items/{id}",
                    "method": "GET",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title" }
                    }
                },
                "episodes": {
                    "url_template": "https://api.example.com/items/{id}/episodes",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/episodes",
                        "fields": { "id": "id", "title": "title", "season": "season", "number": "number" }
                    }
                },
                "streams": {
                    "url_template": "https://api.example.com/episodes/{unit_id}/streams",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/streams",
                        "fields": { "url": "url", "quality": "quality", "format": "format", "headers.Referer": "referer" }
                    }
                }
            }
        })
        .to_string()
    }

    #[test]
    fn parses_and_validates_full_manifest() {
        let manifest = PluginManifest::from_json(&valid_json()).unwrap();
        assert_eq!(manifest.id, "custom-hls-feed");
        assert_eq!(
            manifest.capabilities,
            vec![PluginCapability::Metadata, PluginCapability::Video]
        );
        assert_eq!(manifest.endpoints.len(), 4);
        assert_eq!(
            manifest.endpoints[&PluginAction::Search].specs()[0].method,
            HttpMethod::Get
        );
        assert_eq!(manifest.fallback_media_type(), MediaType::Movie);
        assert!(manifest.has_capability(PluginCapability::Video));
    }

    #[test]
    fn validates_example_manifest_file() {
        let example = include_str!("../../examples/sample_plugin.json");
        let manifest = PluginManifest::from_json(example).unwrap();
        assert!(manifest.has_capability(PluginCapability::Metadata));
        assert!(manifest.endpoints.contains_key(&PluginAction::Search));
        assert!(manifest.endpoints.contains_key(&PluginAction::Details));
    }

    #[test]
    fn rejects_invalid_ids_reserved_ids_and_traversal() {
        for invalid in [
            "",
            "Custom",
            "com espaço",
            "../evil",
            "a/b",
            "a.b",
            "-abc",
            "a".repeat(65).as_str(),
        ] {
            assert!(
                validate_plugin_id(invalid).is_err(),
                "id deveria ser inválido: {invalid:?}"
            );
        }
        for valid in ["custom-opds", "custom_hls_feed", "a", "abc123"] {
            assert!(
                validate_plugin_id(valid).is_ok(),
                "id deveria ser válido: {valid:?}"
            );
        }

        let mut manifest = PluginManifest::from_json(&valid_json()).unwrap();
        manifest.id = "mythra".into();
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn rejects_missing_endpoints_unknown_placeholders_and_bad_fields() {
        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["endpoints"]["search"]["url_template"] =
            serde_json::json!("https://api.example.com/search?q={query}&x={unknown}");
        let err = PluginManifest::from_json(&value.to_string()).unwrap_err();
        assert!(err.to_string().contains("placeholder"));

        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["endpoints"]["search"]["url_template"] =
            serde_json::json!("ftp://api.example.com/search?q={query}");
        assert!(PluginManifest::from_json(&value.to_string()).is_err());

        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["capabilities"] = serde_json::json!(["metadata", "video", "reading"]);
        let err = PluginManifest::from_json(&value.to_string()).unwrap_err();
        assert!(err.to_string().contains("chapters") || err.to_string().contains("pages"));

        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["endpoints"]["search"]["extractor"]["fields"] = serde_json::json!({ "id": "id" });
        let err = PluginManifest::from_json(&value.to_string()).unwrap_err();
        assert!(err.to_string().contains("title"));

        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["endpoints"]["search"]["extractor"]["fields"]["titel"] = serde_json::json!("title");
        assert!(PluginManifest::from_json(&value.to_string()).is_err());

        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["default_headers"] = serde_json::json!({ "Host": "evil.example" });
        assert!(PluginManifest::from_json(&value.to_string()).is_err());
    }

    #[test]
    fn validates_html_css_selectors_and_attributes() {
        let html_manifest = serde_json::json!({
            "id": "custom-opds",
            "name": "Custom OPDS",
            "version": "0.1.0",
            "capabilities": ["metadata", "reading"],
            "default_media_type": "book",
            "endpoints": {
                "search": {
                    "url_template": "https://example.com/search?q={query}",
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "article.book",
                        "fields": {
                            "id": { "selector": "article.book", "attribute": "data-id" },
                            "title": { "selector": "h3" },
                            "poster_url": { "selector": "img.cover", "attribute": "src" }
                        }
                    }
                },
                "details": {
                    "url_template": "https://example.com/book/{id}",
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "main.book",
                        "fields": {
                            "id": { "selector": "main.book", "attribute": "data-id" },
                            "title": { "selector": "h1" }
                        }
                    }
                },
                "chapters": {
                    "url_template": "https://example.com/book/{id}/chapters",
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "li.chapter",
                        "fields": { "id": { "selector": "a", "attribute": "href" }, "title": { "selector": "a" } }
                    }
                },
                "pages": {
                    "url_template": "https://example.com/chapter/{id}/pages",
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "img.page",
                        "fields": { "image_url": { "selector": "img.page", "attribute": "src" } }
                    }
                }
            }
        });
        let manifest = PluginManifest::from_json(&html_manifest.to_string()).unwrap();
        assert_eq!(manifest.fallback_media_type(), MediaType::Book);
        assert!(matches!(
            manifest.endpoints[&PluginAction::Search].specs()[0].extractor,
            ExtractorRule::HtmlCss { .. }
        ));

        let mut broken = html_manifest;
        broken["endpoints"]["search"]["extractor"]["item_selector"] = serde_json::json!("article[");
        assert!(PluginManifest::from_json(&broken.to_string()).is_err());
    }

    #[test]
    fn parses_and_validates_niche_catalog_manifests() {
        let movies_br = PluginManifest::from_json(include_str!(
            "../../plugins-catalog/niche-movies-series-br.json"
        ))
        .expect("manifesto BR deve ser válido");
        assert_eq!(movies_br.id, "niche-movies-series-br");
        assert_eq!(movies_br.capabilities, vec![PluginCapability::Video]);
        assert_eq!(
            movies_br.requires_ids,
            vec!["tmdb_id".to_owned(), "imdb_id".to_owned()]
        );
        assert_eq!(
            movies_br.direct_id_placeholders(PluginAction::Streams),
            vec!["tmdb_id", "imdb_id"]
        );
        let br_ids: Vec<&str> = movies_br
            .mirrors
            .iter()
            .map(|mirror| mirror.id.as_str())
            .collect();
        assert_eq!(
            br_ids,
            vec![
                "superflixapi",
                "pomfy",
                "superflixapi-lat",
                "coruja",
                "zephyr",
                "kairou"
            ]
        );
        for removed in ["tucano", "gaviao", "jade"] {
            assert!(
                !br_ids.contains(&removed),
                "{removed} deve ter sido removido"
            );
        }
        let coruja = movies_br
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "coruja")
            .unwrap();
        assert!(coruja.enabled);
        assert_eq!(coruja.mode, MirrorMode::Embed);
        assert_eq!(coruja.validation_status, ValidationStatus::Validated);
        assert!(!coruja.allow_unsandboxed);
        let coruja_specs = coruja.specs_for(PluginAction::Streams);
        let coruja_urls: Vec<&str> = coruja_specs
            .iter()
            .map(|spec| spec.url_template.as_str())
            .collect();
        assert!(coruja_urls.contains(&"https://v2.watchplay.shop/movie/{tmdb_id}"));
        assert!(
            coruja_urls.contains(&"https://v2.watchplay.shop/tvshow/{tmdb_id}/{season}/{episode}")
        );
        let zephyr = movies_br
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "zephyr")
            .unwrap();
        assert!(!zephyr.enabled, "zephyr deve ficar desativado");
        assert_eq!(zephyr.validation_status, ValidationStatus::Failed);
        assert!(zephyr
            .note
            .as_deref()
            .is_some_and(|note| note.contains("https://cinezo.live/#features")));
        let kairou_br = movies_br
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "kairou")
            .unwrap();
        assert!(kairou_br.enabled);
        assert_eq!(kairou_br.validation_status, ValidationStatus::Validated);
        assert_eq!(kairou_br.mode, MirrorMode::Auto);
        assert!(kairou_br
            .specs_for(PluginAction::Streams)
            .iter()
            .all(|spec| spec.url_template.contains("kairou.space/api/extract")));
        let superflix = movies_br
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "superflixapi")
            .unwrap();
        assert!(!superflix.enabled);
        assert_eq!(superflix.validation_status, ValidationStatus::Failed);
        assert_eq!(superflix.mode, MirrorMode::Embed);
        let superflix_specs = superflix.specs_for(PluginAction::Streams);
        let superflix_urls: Vec<&str> = superflix_specs
            .iter()
            .map(|spec| spec.url_template.as_str())
            .collect();
        assert!(superflix_urls.contains(&"https://superflixapi.boats/filme/{tmdb_id}"));
        assert!(superflix_urls
            .contains(&"https://superflixapi.boats/serie/{tmdb_id}/{season}/{episode}"));
        assert!(superflix
            .note
            .as_deref()
            .is_some_and(|note| note.contains("https://superflixapi.boats/doc")));

        let pomfy = movies_br
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "pomfy")
            .unwrap();
        assert!(!pomfy.enabled);
        assert_eq!(pomfy.validation_status, ValidationStatus::Failed);
        assert_eq!(pomfy.mode, MirrorMode::Embed);
        assert!(pomfy
            .specs_for(PluginAction::Streams)
            .iter()
            .all(|spec| spec.url_template.contains("api.pomfy.stream")));

        let lat = movies_br
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "superflixapi-lat")
            .unwrap();
        assert!(!lat.enabled);
        assert_eq!(lat.mode, MirrorMode::Embed);
        assert_eq!(lat.validation_status, ValidationStatus::Failed);
        assert!(lat
            .specs_for(PluginAction::Streams)
            .iter()
            .all(|spec| spec.url_template.contains("www.superflixapi.lat")));
        assert!(lat
            .note
            .as_deref()
            .is_some_and(|note| note.contains("https://superflixapi.lat/docs")));
        let br_serialized = serde_json::to_string(&movies_br).unwrap();
        assert!(!br_serialized.contains("tvmaze"));
        assert!(!br_serialized.contains("superflixapi.cv"));
        assert!(!br_serialized.contains("embedmovies"));

        let movies_en = PluginManifest::from_json(include_str!(
            "../../plugins-catalog/niche-movies-series-en.json"
        ))
        .expect("manifesto EN deve ser válido");
        assert_eq!(movies_en.id, "niche-movies-series-en");
        assert_eq!(movies_en.capabilities, vec![PluginCapability::Video]);
        assert_eq!(
            movies_en.requires_ids,
            vec!["tmdb_id".to_owned(), "imdb_id".to_owned()]
        );
        let en_ids: Vec<&str> = movies_en
            .mirrors
            .iter()
            .map(|mirror| mirror.id.as_str())
            .collect();
        assert_eq!(
            en_ids,
            vec![
                "torrentio",
                "vidlink",
                "vidfast",
                "vidsrc",
                "embedwave",
                "bingeapi",
                "autoembed",
                "kairou"
            ]
        );
        assert!(!en_ids.contains(&"111movies"));
        let kairou_en = movies_en
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "kairou")
            .unwrap();
        assert!(kairou_en.enabled);
        assert_eq!(kairou_en.validation_status, ValidationStatus::Validated);
        assert_eq!(kairou_en.mode, MirrorMode::Auto);
        assert!(kairou_en
            .note
            .as_deref()
            .is_some_and(|note| note.contains("PoW") && note.contains("Matrix")));
        let torrentio = movies_en
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "torrentio")
            .unwrap();
        assert!(torrentio.enabled);
        assert_eq!(torrentio.mode, MirrorMode::Stremio);
        let torrentio_specs = torrentio.specs_for(PluginAction::Streams);
        let torrentio_urls: Vec<&str> = torrentio_specs
            .iter()
            .map(|spec| spec.url_template.as_str())
            .collect();
        assert!(torrentio_urls.contains(&"https://torrentio.strem.fun/stream/movie/{imdb_id}.json"));
        assert!(torrentio_urls.contains(
            &"https://torrentio.strem.fun/stream/series/{imdb_id}:{season}:{episode}.json"
        ));

        let vidlink = movies_en
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "vidlink")
            .unwrap();
        assert!(vidlink.enabled);
        assert_eq!(vidlink.mode, MirrorMode::Embed);
        assert_eq!(vidlink.validation_status, ValidationStatus::Validated);
        let vidsrc = movies_en
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "vidsrc")
            .unwrap();
        assert!(!vidsrc.enabled);
        assert_eq!(vidsrc.validation_status, ValidationStatus::Failed);
        assert_eq!(vidsrc.note.as_deref(), Some("Anúncios intrusivos"));
        let vidsrc_serialized = serde_json::to_string(vidsrc).unwrap();
        for host in [
            "vidsrc.me",
            "vidsrc.to",
            "vidsrc.pro",
            "vidsrc.cc",
            "vidsrc.xyz",
        ] {
            assert!(
                vidsrc_serialized.contains(host),
                "espelho oficial {host} ausente no vidsrc"
            );
        }
        for id in ["vidfast", "vidsrc", "embedwave", "bingeapi"] {
            let mirror = movies_en
                .mirrors
                .iter()
                .find(|mirror| mirror.id == id)
                .unwrap();
            assert!(!mirror.enabled, "{id} deve estar desativado");
            assert_eq!(mirror.mode, MirrorMode::Embed);
            assert_eq!(mirror.validation_status, ValidationStatus::Failed);
            assert!(mirror.note.as_deref().is_some_and(|note| !note.is_empty()));
        }
        let autoembed = movies_en
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "autoembed")
            .unwrap();
        assert!(!autoembed.enabled);
        assert_eq!(
            autoembed.note.as_deref(),
            Some("Lentidão excessiva / domínio stellarconductornexus.com fora do ar")
        );
        let vidlink = movies_en
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "vidlink")
            .unwrap();
        assert!(vidlink.enabled);
        assert!(vidlink.allow_unsandboxed);
        let en_serialized = serde_json::to_string(&movies_en).unwrap();
        for forbidden in [
            "tvmaze",
            "127.0.0.1:51546",
            "127.0.0.1:7000",
            "127.0.0.1:3000",
            "moviesapi.club",
            "webstreamr",
            "embedmaster",
            "/api/streams/",
        ] {
            assert!(
                !en_serialized.contains(forbidden),
                "conteúdo proibido '{forbidden}' ainda presente no manifesto EN"
            );
        }

        let manga = PluginManifest::from_json(include_str!(
            "../../plugins-catalog/niche-manga-manhwa.json"
        ))
        .expect("manifesto de mangá deve ser válido");
        assert_eq!(manga.id, "niche-manga-manhwa");
        assert_eq!(
            manga.capabilities,
            vec![PluginCapability::Metadata, PluginCapability::Reading]
        );
        let manga_ids: Vec<&str> = manga
            .mirrors
            .iter()
            .map(|mirror| mirror.id.as_str())
            .collect();
        assert_eq!(
            manga_ids,
            vec![
                "comick",
                "mangapill",
                "weebcentral",
                "mangadex",
                "mangafire",
                "sakuramangas"
            ]
        );
        for id in ["mangafire", "sakuramangas"] {
            let mirror = manga.mirrors.iter().find(|mirror| mirror.id == id).unwrap();
            assert!(!mirror.enabled, "{id} deve ficar desativado");
            assert_eq!(mirror.validation_status, ValidationStatus::Failed, "{id}");
            assert!(mirror.note.as_deref().is_some_and(|note| !note.is_empty()));
        }
        let mangafire = manga
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "mangafire")
            .unwrap();
        assert!(mangafire
            .note
            .as_deref()
            .is_some_and(|note| note.contains("VRF") && note.contains("mfcdn3")));
        let sakuramangas = manga
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "sakuramangas")
            .unwrap();
        assert!(sakuramangas
            .note
            .as_deref()
            .is_some_and(|note| note.contains("Cloudflare") && note.contains("sextant")));
        let comick = manga
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "comick")
            .unwrap();
        assert!(!comick.enabled);
        assert_eq!(comick.validation_status, ValidationStatus::Failed);
        assert!(comick
            .note
            .as_deref()
            .is_some_and(|note| note.contains("DoH")));
        assert!(comick
            .specs_for(PluginAction::Search)
            .iter()
            .all(|spec| spec.url_template.contains("api.comick.io")));
        assert!(comick.declares_action(PluginAction::Chapters));
        assert!(comick.declares_action(PluginAction::Pages));
        let comick_pages = &comick.specs_for(PluginAction::Pages)[0];
        match &comick_pages.extractor {
            ExtractorRule::JsonPath { fields, .. } => {
                assert_eq!(
                    fields.get("image_url").map(String::as_str),
                    Some("https://meo.comick.pictures/{b2key}")
                );
            }
            other => panic!("extrator inesperado do Comick: {other:?}"),
        }
        for id in ["mangapill", "weebcentral"] {
            let mirror = manga.mirrors.iter().find(|mirror| mirror.id == id).unwrap();
            assert!(mirror.enabled);
            assert!(mirror
                .specs_for(PluginAction::Search)
                .iter()
                .all(|spec| matches!(spec.extractor, ExtractorRule::HtmlCss { .. })));
        }
        let mangadex = manga
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "mangadex")
            .unwrap();
        assert!(!mangadex.enabled);
        assert_eq!(mangadex.validation_status, ValidationStatus::Failed);
        assert!(mangadex
            .note
            .as_deref()
            .is_some_and(|note| note.contains("PoW") || note.contains("Anubis")));
        let mangadex_pages = &mangadex.specs_for(PluginAction::Pages)[0];
        match &mangadex_pages.extractor {
            ExtractorRule::JsonPath {
                root_path,
                image_url_template,
                ..
            } => {
                assert_eq!(root_path, "/chapter/data");
                assert_eq!(
                    image_url_template.as_deref(),
                    Some("{baseUrl}/data/{chapter.hash}/{item}")
                );
            }
            other => panic!("extrator inesperado: {other:?}"),
        }
        let manga_serialized = serde_json::to_string(&manga).unwrap();
        assert!(!manga_serialized.contains("api.comick.fun"));
        assert!(!manga_serialized.contains("127.0.0.1:4567"));
        assert!(!manga_serialized.contains("suwayomi"));

        let books = PluginManifest::from_json(include_str!(
            "../../plugins-catalog/niche-books-comics.json"
        ))
        .expect("manifesto de livros deve ser válido");
        assert_eq!(books.id, "niche-books-comics");
        assert_eq!(
            books.capabilities,
            vec![PluginCapability::Metadata, PluginCapability::Reading]
        );
        let book_ids: Vec<&str> = books
            .mirrors
            .iter()
            .map(|mirror| mirror.id.as_str())
            .collect();
        assert_eq!(
            book_ids,
            vec![
                "gutendex",
                "openlibrary",
                "archive",
                "google-books",
                "libgen",
                "libgen-is",
                "z-library"
            ]
        );
        assert!(!book_ids.contains(&"standardebooks"));
        let gutendex = books
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "gutendex")
            .unwrap();
        assert!(gutendex.enabled);
        assert_eq!(gutendex.validation_status, ValidationStatus::Validated);
        assert_eq!(
            gutendex.specs_for(PluginAction::Search)[0].url_template,
            "https://gutendex.com/books?search={query}"
        );
        let libgen = books
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "libgen")
            .unwrap();
        assert!(!libgen.enabled, "libgen deve ficar OFF por padrão");
        assert_eq!(libgen.validation_status, ValidationStatus::Failed);
        assert!(libgen
            .note
            .as_deref()
            .is_some_and(|note| note.contains("Desativado (OFF)")));
        let libgen_search = &libgen.specs_for(PluginAction::Search)[0];
        assert!(libgen_search
            .url_template
            .contains("libgen.la/index.php?req={query}"));
        assert!(matches!(
            libgen_search.extractor,
            ExtractorRule::Regex { .. }
        ));
        let libgen_details = &libgen.specs_for(PluginAction::Details)[0];
        assert!(matches!(
            libgen_details.extractor,
            ExtractorRule::Regex { .. }
        ));
        let libgen_chapters = &libgen.specs_for(PluginAction::Chapters)[0];
        assert!(matches!(
            libgen_chapters.extractor,
            ExtractorRule::Regex { .. }
        ));
        assert!(libgen
            .note
            .as_deref()
            .is_some_and(|note| note.contains("booksdl.lc") && note.contains("language:")));
        for id in ["libgen-is", "z-library"] {
            let mirror = books.mirrors.iter().find(|mirror| mirror.id == id).unwrap();
            assert!(!mirror.enabled, "{id} deve ficar desativado");
            assert_eq!(mirror.validation_status, ValidationStatus::Failed, "{id}");
            assert!(mirror.note.as_deref().is_some_and(|note| !note.is_empty()));
        }
        let zlibrary = books
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "z-library")
            .unwrap();
        assert!(zlibrary
            .note
            .as_deref()
            .is_some_and(|note| note.contains("DiamWall") && note.contains("login")));
        let openlibrary = books
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "openlibrary")
            .unwrap();
        assert!(openlibrary.enabled);
        let openlibrary_search = &openlibrary.specs_for(PluginAction::Search)[0];
        assert!(openlibrary_search
            .url_template
            .contains("openlibrary.org/search.json?q={query}&limit=20"));
        match &openlibrary_search.extractor {
            ExtractorRule::JsonPath { fields, .. } => {
                assert_eq!(
                    fields.get("poster_url").map(String::as_str),
                    Some("https://covers.openlibrary.org/b/id/{cover_i}-L.jpg")
                );
            }
            other => panic!("extrator inesperado: {other:?}"),
        }
        let archive = books
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "archive")
            .unwrap();
        assert!(archive.enabled);
        assert!(archive
            .specs_for(PluginAction::Search)
            .iter()
            .any(|spec| spec
                .url_template
                .contains("https://archive.org/advancedsearch.php?q={query}&output=json")
                || spec.url_template.contains(
                    "https://archive.org/advancedsearch.php?q={query}%20AND%20language%3A%28{language_name}%29&output=json",
                )));
        assert!(archive
            .specs_for(PluginAction::Search)
            .iter()
            .any(|spec| match &spec.extractor {
                ExtractorRule::JsonPath { fields, .. } => fields
                    .get("external_ids.ia")
                    .is_some_and(|value| value == "identifier"),
                _ => false,
            }));
        assert!(archive
            .specs_for(PluginAction::Pages)
            .iter()
            .any(|spec| spec.url_template == "https://archive.org/download/{ia_id}/{ia_id}.pdf"));
        let google = books
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "google-books")
            .unwrap();
        assert!(google.enabled);
        assert_eq!(google.validation_status, ValidationStatus::Pending);
        assert!(google.note.as_deref().is_some_and(|note| {
            note.contains("API key") && note.contains("429") && note.contains("SQLite")
        }));
        let books_serialized = serde_json::to_string(&books).unwrap();
        assert!(!books_serialized.contains("getcomics"));
        assert!(!books_serialized.contains("standardebooks.org"));

        let anime =
            PluginManifest::from_json(include_str!("../../plugins-catalog/niche-anime.json"))
                .expect("manifesto de anime deve ser válido");
        assert_eq!(anime.id, "niche-anime");
        assert_eq!(anime.capabilities, vec![PluginCapability::Video]);
        assert_eq!(anime.requires_ids, vec!["anilist_id".to_owned()]);
        assert_eq!(
            anime.direct_id_placeholders(PluginAction::Streams),
            vec!["anilist_id"]
        );
        let anime_ids: Vec<&str> = anime
            .mirrors
            .iter()
            .map(|mirror| mirror.id.as_str())
            .collect();
        assert_eq!(
            anime_ids,
            vec![
                "aniflow",
                "aniflow-embed",
                "megaplay",
                "megaplay-su",
                "kairou",
                "goyabu"
            ]
        );
        for removed in ["anibd", "anidb", "anineko", "hianime"] {
            assert!(
                !anime_ids.contains(&removed),
                "{removed} deve ter sido removido"
            );
        }
        let goyabu = anime
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "goyabu")
            .unwrap();
        assert!(goyabu.enabled, "goyabu deve estar ON com bypass Cloudflare");
        assert_eq!(goyabu.validation_status, ValidationStatus::Pending);
        assert!(goyabu.note.as_deref().is_some_and(|note| {
            note.contains("Cloudflare")
                && note.contains("cf_clearance")
                && note.contains("WebviewWindow")
        }));
        let kairou_anime = anime
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "kairou")
            .unwrap();
        assert!(kairou_anime.enabled);
        assert_eq!(kairou_anime.validation_status, ValidationStatus::Validated);
        assert_eq!(kairou_anime.mode, MirrorMode::Auto);
        assert!(kairou_anime
            .specs_for(PluginAction::Streams)
            .iter()
            .all(
                |spec| spec.url_template.contains("kairou.space/api/extract")
                    && spec.url_template.contains("anilistId={anilist_id}")
                    && spec.url_template.contains("episode={episode}")
            ));
        assert!(kairou_anime.note.as_deref().is_some_and(|note| {
            note.contains("Sakura Anime") && note.contains("Frieren") && note.contains("PoW")
        }));
        for id in ["aniflow", "aniflow-embed", "megaplay", "kairou"] {
            let mirror = anime.mirrors.iter().find(|mirror| mirror.id == id).unwrap();
            assert!(mirror.enabled, "{id} deve estar habilitado");
            assert!(mirror
                .specs_for(PluginAction::Streams)
                .iter()
                .all(|spec| spec.url_template.contains("{anilist_id}")
                    || spec.url_template.contains("{episode}")));
        }
        let megaplay_su = anime
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "megaplay-su")
            .unwrap();
        assert!(!megaplay_su.enabled, "megaplay-su deve ficar desativado");
        assert_eq!(megaplay_su.validation_status, ValidationStatus::Failed);
        assert!(megaplay_su
            .note
            .as_deref()
            .is_some_and(|note| note.contains("https://ani.megaplay.su/#docs-usage")));
        assert!(megaplay_su
            .specs_for(PluginAction::Streams)
            .iter()
            .any(|spec| spec
                .url_template
                .contains("/api/ani/{anilist_id}/{episode}/sub")));
        let aniflow = anime
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "aniflow")
            .unwrap();
        assert_eq!(aniflow.mode, MirrorMode::Auto);
        assert!(aniflow
            .specs_for(PluginAction::Streams)
            .iter()
            .all(|spec| spec.url_template.contains("api.aniflow.cc")
                && spec.url_template.contains("anilistId={anilist_id}")
                && spec.url_template.contains("episode={episode}")));
        for id in ["aniflow-embed", "megaplay"] {
            let mirror = anime.mirrors.iter().find(|mirror| mirror.id == id).unwrap();
            assert_eq!(
                mirror.mode,
                MirrorMode::Embed,
                "{id} deve usar fallback embed"
            );
        }
    }

    #[test]
    fn parses_endpoint_fallbacks_and_rejects_invalid_timeout_or_empty_fallbacks() {
        let value = serde_json::json!({
            "id": "fallback-plugin",
            "name": "Fallback Plugin",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "endpoints": {
                "search": {
                    "fallbacks": [
                        {
                            "url_template": "https://one.example/search?q={query}",
                            "min_timeout_ms": 1200,
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        {
                            "url_template": "https://two.example/search?q={query}",
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        }
                    ],
                    "min_timeout_ms": 2500
                },
                "details": {
                    "url_template": "https://one.example/item/{id}",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title" }
                    }
                }
            }
        });
        let manifest = PluginManifest::from_json(&value.to_string()).unwrap();
        let search = &manifest.endpoints[&PluginAction::Search];
        assert_eq!(search.specs().len(), 2);
        assert_eq!(search.default_timeout_ms(), Some(2500));
        assert_eq!(search.specs()[0].min_timeout_ms, Some(1200));
        assert_eq!(manifest.endpoints[&PluginAction::Details].specs().len(), 1);

        let mut invalid_timeout = value.clone();
        invalid_timeout["endpoints"]["search"]["fallbacks"][0]["min_timeout_ms"] =
            serde_json::json!(0);
        assert!(PluginManifest::from_json(&invalid_timeout.to_string()).is_err());

        let mut empty_fallbacks = value;
        empty_fallbacks["endpoints"]["search"] = serde_json::json!({ "fallbacks": [] });
        let err = PluginManifest::from_json(&empty_fallbacks.to_string()).unwrap_err();
        assert!(err.to_string().contains("fallbacks"));
    }

    #[test]
    fn parses_base_url_media_types_capability_aliases_and_rejects_unknown_fields() {
        let value = serde_json::json!({
            "id": "alias-plugin",
            "name": "Alias Plugin",
            "version": "1.0.0",
            "capabilities": ["catalog", "stream", "reader"],
            "media_types": ["series", "movie"],
            "base_url": "https://site.example",
            "headers": { "User-Agent": "Alias/1.0" },
            "endpoints": {
                "search": {
                    "url_template": "/buscar?q={query}",
                    "headers": { "Referer": "https://site.example/" },
                    "extractor": {
                        "type": "regex",
                        "pattern": "href=\"(?P<url>/item/[^\"]+)\"[^>]*>(?P<title>[^<]+)",
                        "fields": { "id": "url", "title": "title" }
                    }
                },
                "details": {
                    "url_template": "{base_url}{id}",
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "main",
                        "fields": {
                            "id": { "selector": "main", "attribute": "data-id" },
                            "title": { "selector": "h1" },
                            "year": { "selector": "time", "attribute": "datetime" }
                        }
                    }
                },
                "episodes": {
                    "url_template": "/item/{media_id}/episodios",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/episodes",
                        "fields": { "id": "id", "title": "title" }
                    }
                },
                "streams": {
                    "url_template": "/watch/{unit_id}",
                    "extractor": {
                        "type": "regex",
                        "pattern": "file\\s*:\\s*[\"'](?P<media>[^\"']+\\.m3u8[^\"']*)",
                        "fields": { "url": "media" }
                    }
                },
                "chapters": {
                    "url_template": "/item/{media_id}/capitulos",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/chapters",
                        "fields": { "id": "id", "title": "title" }
                    }
                },
                "pages": {
                    "url_template": "/read/{unit_id}",
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "img.page",
                        "fields": {
                            "image_url": { "selector": "img.page", "attribute": "src" }
                        }
                    }
                }
            }
        });
        let manifest = PluginManifest::from_json(&value.to_string()).unwrap();
        assert_eq!(
            manifest.capabilities,
            vec![
                PluginCapability::Metadata,
                PluginCapability::Video,
                PluginCapability::Reading
            ]
        );
        assert_eq!(
            manifest.media_types,
            vec![MediaType::Series, MediaType::Movie]
        );
        assert!(manifest.supports_media_type(Some(MediaType::Series)));
        assert!(!manifest.supports_media_type(Some(MediaType::Anime)));
        assert_eq!(manifest.base_url.as_deref(), Some("https://site.example"));
        assert_eq!(
            manifest
                .default_headers
                .get("User-Agent")
                .map(String::as_str),
            Some("Alias/1.0")
        );
        assert_eq!(
            manifest.endpoints[&PluginAction::Search].specs()[0]
                .headers
                .get("Referer")
                .map(String::as_str),
            Some("https://site.example/")
        );

        let mut unknown_top = value.clone();
        unknown_top["campo_inexistente"] = serde_json::json!(true);
        assert!(PluginManifest::from_json(&unknown_top.to_string()).is_err());

        let mut unknown_spec = value.clone();
        unknown_spec["endpoints"]["search"]["fallbacks"] = serde_json::json!(null);
        unknown_spec["endpoints"]["search"]["campo_inexistente"] = serde_json::json!(1);
        assert!(PluginManifest::from_json(&unknown_spec.to_string()).is_err());

        let mut relative_without_base = value.clone();
        relative_without_base["base_url"] = serde_json::Value::Null;
        assert!(PluginManifest::from_json(&relative_without_base.to_string()).is_err());

        let mut bad_regex_group = value.clone();
        bad_regex_group["endpoints"]["streams"]["extractor"]["fields"]["url"] =
            serde_json::json!("grupo_inexistente");
        assert!(PluginManifest::from_json(&bad_regex_group.to_string()).is_err());

        let mut invalid_requires = value;
        invalid_requires["requires_ids"] = serde_json::json!(["tmdb_id", "slug"]);
        let err = PluginManifest::from_json(&invalid_requires.to_string()).unwrap_err();
        assert!(err.to_string().contains("requires_ids"), "{err}");
    }

    #[test]
    fn catalog_manifests_default_mirrors_match_health_policy() {
        let expectations: [(&str, &str, &[&str], &[&str]); 4] = [
            (
                "niche-movies-series-br",
                include_str!("../../plugins-catalog/niche-movies-series-br.json"),
                &["coruja", "kairou"],
                &["superflixapi", "superflixapi-lat", "pomfy", "zephyr"],
            ),
            (
                "niche-anime",
                include_str!("../../plugins-catalog/niche-anime.json"),
                &["megaplay", "aniflow-embed", "aniflow", "kairou", "goyabu"],
                &["megaplay-su"],
            ),
            (
                "niche-manga-manhwa",
                include_str!("../../plugins-catalog/niche-manga-manhwa.json"),
                &["mangapill", "weebcentral"],
                &["comick", "mangadex", "mangafire", "sakuramangas"],
            ),
            (
                "niche-books-comics",
                include_str!("../../plugins-catalog/niche-books-comics.json"),
                &["gutendex", "openlibrary", "archive", "google-books"],
                &["libgen", "libgen-is", "z-library"],
            ),
        ];

        for (plugin_id, raw, expected_on, expected_off) in expectations {
            let manifest = PluginManifest::from_json(raw)
                .unwrap_or_else(|error| panic!("{plugin_id}: {error}"));
            assert_eq!(manifest.id, plugin_id);
            for id in expected_on {
                let mirror = manifest
                    .mirrors
                    .iter()
                    .find(|mirror| mirror.id == *id)
                    .unwrap_or_else(|| panic!("{plugin_id}: espelho '{id}' ausente"));
                assert!(
                    mirror.enabled,
                    "{plugin_id}: '{id}' deve ficar ON por padrão"
                );
                assert_ne!(
                    mirror.validation_status,
                    ValidationStatus::Failed,
                    "{plugin_id}: '{id}' não deve estar failed"
                );
            }
            for id in expected_off {
                let mirror = manifest
                    .mirrors
                    .iter()
                    .find(|mirror| mirror.id == *id)
                    .unwrap_or_else(|| panic!("{plugin_id}: espelho '{id}' ausente"));
                assert!(
                    !mirror.enabled,
                    "{plugin_id}: '{id}' deve ficar OFF por padrão"
                );
            }
            for mirror in &manifest.mirrors {
                let expected = expected_on.contains(&mirror.id.as_str());
                assert_eq!(
                    mirror.enabled, expected,
                    "{plugin_id}: estado inesperado para '{}'",
                    mirror.id
                );
            }
        }
    }
}
