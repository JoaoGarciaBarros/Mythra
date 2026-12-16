//! Provedor **Gutendex** (catálogo JSON do Project Gutenberg).
//!
//! É ao mesmo tempo [`MetadataProvider`] e [`ReadingProvider`]:
//!
//! * Metadados: busca em `GET {base}?search={query}` e detalhes em
//!   `GET {base}/{id}`. Base padrão: `https://gutendex.com/books`.
//! * Leitura: baixa a versão HTML (ou texto UTF-8) do livro, remove o
//!   cabeçalho/rodapé padrão do Project Gutenberg, sanitiza tags perigosas com
//!   `ammonia`, pagina o conteúdo em blocos de ~[`PAGE_TARGET_CHARS`]
//!   caracteres respeitando parágrafos e devolve `PageSource.content`.
//! * EPUB: quando disponível, é exposto como unidade de download direto
//!   (`download_url`), sem tentar paginar o arquivo.
//!
//! ## IDs
//!
//! * Mídia: `gutendex:{book_id}`.
//! * Capítulo de leitura: `gutendex:{book_id}:html`.
//! * Unidade de download: `gutendex:{book_id}:epub`.

use std::collections::HashMap;

use async_trait::async_trait;
use ego_tree::NodeRef;
use futures_util::StreamExt;
use reqwest::Client;
use scraper::{ElementRef, Html, Node};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::{ContentUnit, MediaItem, MediaType, PageSource};
use crate::traits::{MetadataProvider, ReadingProvider};

/// Identificador do provedor no registro e em `MediaItem.provider_id`.
pub const PROVIDER_ID: &str = "gutendex";

/// Base pública da API do Gutendex.
pub const DEFAULT_BASE_URL: &str = "https://gutendex.com/books";

/// Nome exibido na interface.
pub const DISPLAY_NAME: &str = "Gutendex (Project Gutenberg)";

/// Alvo aproximado de caracteres visíveis por página de leitura.
pub const PAGE_TARGET_CHARS: usize = 3500;

const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;
const MAX_BOOK_CONTENT_BYTES: usize = 12 * 1024 * 1024;
const START_MARKER_SEARCH_LIMIT: usize = 100_000;

const START_MARKERS: [&str; 2] = [
    "START OF THE PROJECT GUTENBERG EBOOK",
    "START OF THIS PROJECT GUTENBERG EBOOK",
];
const END_MARKERS: [&str; 2] = [
    "END OF THE PROJECT GUTENBERG EBOOK",
    "END OF THIS PROJECT GUTENBERG EBOOK",
];

/// Tags permitidas no HTML dos livros (subconjunto seguro e orientado a leitura).
const READING_TAGS: [&str; 41] = [
    "p",
    "br",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "pre",
    "code",
    "em",
    "strong",
    "i",
    "b",
    "u",
    "s",
    "ul",
    "ol",
    "li",
    "hr",
    "a",
    "img",
    "table",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "th",
    "td",
    "caption",
    "sup",
    "sub",
    "dl",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "div",
    "span",
    "del",
];

/// Tags removidas junto com todo o seu conteúdo (não apenas as tags).
const CLEAN_CONTENT_TAGS: [&str; 7] = [
    "script", "style", "iframe", "object", "embed", "noscript", "template",
];

/// Provedor Gutendex: metadados e leitura de livros do Project Gutenberg.
#[derive(Clone)]
pub struct GutendexProvider {
    client: Client,
    base_url: Url,
}

impl GutendexProvider {
    /// Cria o provedor com a base pública `https://gutendex.com/books`.
    pub fn new(client: Client) -> Result<Self> {
        Self::with_base_url(client, DEFAULT_BASE_URL)
    }

    /// Cria o provedor com uma URL base alternativa (mock, proxy ou espelho).
    ///
    /// A base deve apontar para o recurso de livros (ex.:
    /// `https://gutendex.com/books` ou `http://127.0.0.1:9000/books`).
    pub fn with_base_url(client: Client, base_url: &str) -> Result<Self> {
        let mut base_url = Url::parse(base_url).map_err(|error| {
            MythraError::InvalidInput(format!("URL base inválida para o Gutendex: {error}"))
        })?;

        if !matches!(base_url.scheme(), "http" | "https") || base_url.host_str().is_none() {
            return Err(MythraError::InvalidInput(
                "a URL base do Gutendex deve usar http/https e ter um host".to_owned(),
            ));
        }

        base_url.set_query(None);
        base_url.set_fragment(None);

        // A API do Gutendex (Cloudflare/Django) só responde de forma confiável
        // com barra final: `/books/?search=...` e `/books/{id}/`. URLs sem a
        // barra podem ficar penduradas até o timeout.
        let normalized_path = format!("{}/", base_url.path().trim_end_matches('/'));
        base_url.set_path(&normalized_path);

        Ok(Self { client, base_url })
    }

    fn search_url(&self, query: &str) -> Result<Url> {
        let mut url = self.base_url.clone();
        url.query_pairs_mut()
            .clear()
            .append_pair("search", query.trim());
        Ok(url)
    }

    fn detail_url(&self, book_id: u64) -> Result<Url> {
        self.base_url.join(&format!("{book_id}/")).map_err(|error| {
            MythraError::InvalidInput(format!(
                "não foi possível montar a URL de detalhes do Gutendex: {error}"
            ))
        })
    }

    /// Executa a busca e devolve os DTOs crus do Gutendex.
    async fn search_books(&self, query: &str) -> Result<Vec<BookDto>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MythraError::InvalidInput(
                "a consulta de busca não pode ser vazia".to_owned(),
            ));
        }

        let url = self.search_url(query)?;
        let response: BooksResponse = self.fetch_json(url, None).await?;
        Ok(response.results)
    }

    /// Busca os dados completos de um livro (inclui `formats`).
    async fn fetch_book(&self, book_id: u64) -> Result<BookDto> {
        let url = self.detail_url(book_id)?;
        let not_found = format!("Gutendex não encontrou o livro #{book_id}");
        self.fetch_json(url, Some(not_found)).await
    }

    async fn fetch_item(&self, media_id: &str) -> Result<MediaItem> {
        let book_id = parse_book_id(media_id)?;
        let book = self.fetch_book(book_id).await?;
        Ok(map_book(book))
    }

    async fn fetch_json<T: DeserializeOwned>(
        &self,
        url: Url,
        not_found: Option<String>,
    ) -> Result<T> {
        let response = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| {
                MythraError::Upstream(format!("Gutendex: falha na requisição: {error}"))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES)
                .await
                .unwrap_or_default();
            let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();

            if status.as_u16() == 404 {
                if let Some(message) = not_found {
                    return Err(MythraError::NotFound(message));
                }
            }

            return Err(MythraError::UpstreamStatus {
                provider: PROVIDER_ID.to_owned(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let body = read_body_limited(response, MAX_JSON_BYTES).await?;
        serde_json::from_slice::<T>(&body).map_err(|error| {
            MythraError::InvalidResponse(format!("Gutendex retornou JSON inesperado: {error}"))
        })
    }

    /// Baixa o HTML/texto UTF-8 de um livro com limite de tamanho.
    async fn fetch_book_content(&self, url: &str) -> Result<String> {
        let response = self
            .client
            .get(url)
            .header(
                reqwest::header::ACCEPT,
                "text/html, application/xhtml+xml, text/plain;q=0.9, */*;q=0.5",
            )
            .send()
            .await
            .map_err(|error| {
                MythraError::Upstream(format!(
                    "Gutendex: falha ao baixar o conteúdo do livro: {error}"
                ))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES)
                .await
                .unwrap_or_default();
            let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();
            return Err(MythraError::UpstreamStatus {
                provider: PROVIDER_ID.to_owned(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let body = read_body_limited(response, MAX_BOOK_CONTENT_BYTES).await?;
        String::from_utf8(body).map_err(|error| {
            MythraError::InvalidResponse(format!(
                "o conteúdo do livro não está em UTF-8 válido: {error}"
            ))
        })
    }
}

#[async_trait]
impl MetadataProvider for GutendexProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn name(&self) -> &str {
        DISPLAY_NAME
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        matches!(media_type, None | Some(MediaType::Book))
    }

    async fn search(&self, query: &str, media_type: Option<MediaType>) -> Result<Vec<MediaItem>> {
        if let Some(requested) = media_type {
            if requested != MediaType::Book {
                return Err(MythraError::UnsupportedMediaType(format!(
                    "Gutendex fornece apenas livros (book), não '{requested}'"
                )));
            }
        }

        let books = self.search_books(query).await?;
        Ok(books.into_iter().map(map_book).collect())
    }

    async fn get_details(&self, id: &str) -> Result<MediaItem> {
        self.fetch_item(id).await
    }
}

#[async_trait]
impl ReadingProvider for GutendexProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn name(&self) -> &str {
        DISPLAY_NAME
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        matches!(media_type, None | Some(MediaType::Book))
    }

    async fn search(&self, query: &str) -> Result<Vec<MediaItem>> {
        let books = self.search_books(query).await?;
        Ok(books.into_iter().map(map_book).collect())
    }

    async fn get_chapters(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        let book_id = parse_book_id(media_id)?;
        let book = self.fetch_book(book_id).await?;
        Ok(chapters_from_book(&book))
    }

    async fn get_pages(&self, chapter_id: &str) -> Result<Vec<PageSource>> {
        let (book_id, kind) = parse_chapter_id(chapter_id)?;
        if kind == ChapterKind::Epub {
            return Err(MythraError::UnsupportedMediaType(format!(
                "'{chapter_id}' é uma unidade de download EPUB, não um capítulo paginável; use a unidade :html"
            )));
        }

        let book = self.fetch_book(book_id).await?;
        let Some(source) = pick_content_source(&book.formats) else {
            return Err(MythraError::UnsupportedMediaType(format!(
                "o livro #{book_id} não possui conteúdo HTML ou texto para leitura paginada"
            )));
        };

        let raw = self.fetch_book_content(&source.url).await?;
        let pages = match source.format {
            ContentFormat::Html => sanitize_and_paginate_html(&raw, PAGE_TARGET_CHARS),
            ContentFormat::PlainText => paginate_plain_text(&raw, PAGE_TARGET_CHARS),
        };

        Ok(pages
            .into_iter()
            .enumerate()
            .map(|(position, html)| PageSource {
                index: u32::try_from(position + 1).unwrap_or(u32::MAX),
                image_url: String::new(),
                headers: HashMap::new(),
                content: Some(html),
            })
            .collect())
    }

    async fn get_details(&self, media_id: &str) -> Result<MediaItem> {
        self.fetch_item(media_id).await
    }
}

// -------------------------------------------------------------------------
// DTOs do Gutendex e mapeamento para os modelos unificados
// -------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct BooksResponse {
    #[serde(default)]
    results: Vec<BookDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct PersonDto {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct BookDto {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    authors: Vec<PersonDto>,
    #[serde(default)]
    subjects: Vec<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    formats: HashMap<String, String>,
}

impl BookDto {
    fn display_title(&self) -> String {
        let title = self.title.trim();
        if title.is_empty() {
            format!("Livro #{}", self.id)
        } else {
            title.to_owned()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentFormat {
    Html,
    PlainText,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContentSource {
    format: ContentFormat,
    url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChapterKind {
    Html,
    Epub,
}

fn nonempty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut truncated: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn build_synopsis(book: &BookDto) -> Option<String> {
    let mut parts = Vec::new();

    let authors: Vec<String> = book
        .authors
        .iter()
        .filter_map(|person| nonempty(&person.name))
        .collect();
    if !authors.is_empty() {
        parts.push(format!("Autores: {}", authors.join(", ")));
    }

    let subjects: Vec<String> = book
        .subjects
        .iter()
        .filter_map(|subject| nonempty(subject))
        .collect();
    if !subjects.is_empty() {
        let shown: Vec<String> = subjects
            .iter()
            .take(4)
            .map(|subject| truncate_chars(subject, 90))
            .collect();
        let remaining = subjects.len().saturating_sub(shown.len());
        let extra = if remaining > 0 {
            format!(" (+{remaining})")
        } else {
            String::new()
        };
        parts.push(format!("Assuntos: {}{}", shown.join("; "), extra));
    }

    let languages: Vec<String> = book
        .languages
        .iter()
        .filter_map(|language| nonempty(language))
        .collect();
    if !languages.is_empty() {
        parts.push(format!("Idiomas: {}", languages.join(", ")));
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn find_format_url(
    formats: &HashMap<String, String>,
    predicate: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut keys: Vec<&String> = formats.keys().collect();
    keys.sort();

    for key in keys {
        let lowered = key.trim().to_ascii_lowercase();
        if predicate(&lowered) {
            if let Some(url) = formats.get(key).and_then(|value| nonempty(value)) {
                return Some(url);
            }
        }
    }
    None
}

fn is_html_format(key: &str) -> bool {
    key == "text/html" || key.starts_with("text/html;")
}

fn is_utf8_plain_format(key: &str) -> bool {
    key.replace(' ', "") == "text/plain;charset=utf-8"
}

fn is_any_plain_format(key: &str) -> bool {
    key.starts_with("text/plain")
}

fn is_epub_format(key: &str) -> bool {
    key == "application/epub+zip" || key.starts_with("application/epub+zip;")
}

fn is_jpeg_format(key: &str) -> bool {
    key == "image/jpeg"
}

/// Escolhe a melhor fonte textual: HTML, depois `text/plain; charset=utf-8` e,
/// por fim, qualquer `text/plain`.
fn pick_content_source(formats: &HashMap<String, String>) -> Option<ContentSource> {
    if let Some(url) = find_format_url(formats, is_html_format) {
        return Some(ContentSource {
            format: ContentFormat::Html,
            url,
        });
    }
    if let Some(url) = find_format_url(formats, is_utf8_plain_format) {
        return Some(ContentSource {
            format: ContentFormat::PlainText,
            url,
        });
    }
    find_format_url(formats, is_any_plain_format).map(|url| ContentSource {
        format: ContentFormat::PlainText,
        url,
    })
}

fn map_book(book: BookDto) -> MediaItem {
    let title = book.display_title();
    let synopsis = build_synopsis(&book);
    let poster_url = find_format_url(&book.formats, is_jpeg_format);
    let mut external_ids = HashMap::new();
    external_ids.insert("gutendex".to_owned(), book.id.to_string());

    MediaItem {
        id: format!("{PROVIDER_ID}:{}", book.id),
        external_ids,
        tmdb_id: None,
        imdb_id: None,
        anilist_id: None,
        title,
        synopsis,
        poster_url,
        banner_url: None,
        alternative_titles: Vec::new(),
        year: None,
        rating: None,
        media_type: MediaType::Book,
        provider_id: PROVIDER_ID.to_owned(),
    }
}

fn chapters_from_book(book: &BookDto) -> Vec<ContentUnit> {
    let mut chapters = Vec::new();

    if pick_content_source(&book.formats).is_some() {
        chapters.push(ContentUnit::Chapter {
            id: format!("{PROVIDER_ID}:{}:html", book.id),
            volume: None,
            number: 1.0,
            title: "Texto completo".to_owned(),
            scanlator: None,
            download_url: None,
        });
    }

    if let Some(epub_url) = find_format_url(&book.formats, is_epub_format) {
        let number = if chapters.is_empty() { 1.0 } else { 2.0 };
        chapters.push(ContentUnit::Chapter {
            id: format!("{PROVIDER_ID}:{}:epub", book.id),
            volume: None,
            number,
            title: "Baixar EPUB".to_owned(),
            scanlator: None,
            download_url: Some(epub_url),
        });
    }

    chapters
}

fn parse_book_id(media_id: &str) -> Result<u64> {
    let raw = media_id.trim();
    let raw = raw.strip_prefix("gutendex:").unwrap_or(raw);
    if raw.is_empty() || raw.contains(':') {
        return Err(MythraError::InvalidInput(format!(
            "id de livro Gutendex inválido '{media_id}'; use gutendex:{{id}}"
        )));
    }
    raw.parse::<u64>().map_err(|_| {
        MythraError::InvalidInput(format!(
            "id de livro Gutendex inválido '{media_id}'; o id deve ser numérico"
        ))
    })
}

fn parse_chapter_id(chapter_id: &str) -> Result<(u64, ChapterKind)> {
    let trimmed = chapter_id.trim();
    let raw = trimmed.strip_prefix("gutendex:").unwrap_or(trimmed);
    let Some((id_part, suffix)) = raw.split_once(':') else {
        return Err(MythraError::InvalidInput(format!(
            "chapter_id inválido '{chapter_id}'; use gutendex:{{id}}:html ou gutendex:{{id}}:epub"
        )));
    };

    if id_part.is_empty() || suffix.is_empty() || suffix.contains(':') {
        return Err(MythraError::InvalidInput(format!(
            "chapter_id inválido '{chapter_id}'; use gutendex:{{id}}:html ou gutendex:{{id}}:epub"
        )));
    }

    let book_id = id_part.parse::<u64>().map_err(|_| {
        MythraError::InvalidInput(format!(
            "chapter_id inválido '{chapter_id}'; o id do livro deve ser numérico"
        ))
    })?;

    let kind = match suffix.to_ascii_lowercase().as_str() {
        "html" => ChapterKind::Html,
        "epub" => ChapterKind::Epub,
        other => {
            return Err(MythraError::InvalidInput(format!(
                "sufixo de capítulo Gutendex desconhecido '{other}'; use html ou epub"
            )));
        }
    };

    Ok((book_id, kind))
}

// -------------------------------------------------------------------------
// Boilerplate, sanitização e paginação
// -------------------------------------------------------------------------

/// Remove o cabeçalho e o rodapé padrão do Project Gutenberg.
///
/// Funciona tanto para HTML quanto para texto puro: localiza os marcadores
/// `*** START OF THE PROJECT GUTENBERG EBOOK ... ***` e
/// `*** END OF THE PROJECT GUTENBERG EBOOK ... ***` (com ou sem espaço após os
/// asteriscos). Se os marcadores não existirem, devolve o conteúdo original.
fn strip_gutenberg_boilerplate(raw: &str) -> &str {
    let upper = raw.to_ascii_uppercase();

    let mut start = 0usize;
    if let Some((marker_pos, content_start)) = find_start_marker(&upper) {
        if marker_pos <= START_MARKER_SEARCH_LIMIT && content_start < raw.len() {
            start = content_start;
        }
    }

    let mut end = raw.len();
    if let Some(marker_start) = find_end_marker(&upper, start) {
        if marker_start > start {
            end = marker_start;
        }
    }

    if end <= start {
        return raw;
    }

    &raw[start..end]
}

/// Localiza o marcador de início e retorna `(posição do marcador, início do conteúdo)`.
fn find_start_marker(upper: &str) -> Option<(usize, usize)> {
    for phrase in START_MARKERS {
        let Some(pos) = upper.find(phrase) else {
            continue;
        };

        let after_key = pos + phrase.len();
        let has_opening_stars = upper[..pos].trim_end().ends_with("***");
        let closing_stars = upper[after_key..]
            .find("***")
            .map(|relative| after_key + relative)
            .filter(|closing| closing.saturating_sub(after_key) <= 512);

        if !has_opening_stars && closing_stars.is_none() {
            // Evita cortar o livro se a frase aparecer no meio do texto sem o
            // formato de marcador do Gutenberg.
            continue;
        }

        if let Some(closing) = closing_stars {
            return Some((pos, closing + 3));
        }

        // Sem asteriscos de fechamento: corta até o fim da linha do marcador.
        let line_end = upper[after_key..]
            .find('\n')
            .map(|relative| after_key + relative + 1)
            .unwrap_or(upper.len());
        return Some((pos, line_end));
    }
    None
}

/// Localiza o início (incluindo os `***` anteriores, se houver) do rodapé.
fn find_end_marker(upper: &str, start: usize) -> Option<usize> {
    let mut best: Option<usize> = None;

    for phrase in END_MARKERS {
        let Some(relative) = upper[start..].find(phrase) else {
            continue;
        };
        let pos = start + relative;

        // Inclui os `***` imediatamente anteriores ao texto do marcador.
        let trimmed_len = upper[..pos].trim_end().len();
        let marker_start =
            if trimmed_len >= 3 && &upper.as_bytes()[trimmed_len - 3..trimmed_len] == b"***" {
                trimmed_len - 3
            } else {
                pos
            };
        let candidate = marker_start.max(start);
        best = Some(best.map_or(candidate, |current| current.min(candidate)));
    }

    best
}

/// Sanitiza HTML de livro com `ammonia`: mantém apenas tags de leitura,
/// remove `script`/`style`/`iframe` (com conteúdo), atributos de evento, URLs
/// relativas e esquemas perigosos como `javascript:`.
fn sanitize_book_html(raw_html: &str) -> String {
    let mut builder = ammonia::Builder::default();
    builder
        .tags(READING_TAGS.iter().copied().collect())
        .clean_content_tags(CLEAN_CONTENT_TAGS.iter().copied().collect())
        .link_rel(Some("noopener noreferrer"))
        .url_relative(ammonia::UrlRelative::Deny);

    builder.clean(raw_html).to_string()
}

/// Aplica strip do boilerplate, sanitização e paginação ao HTML cru do Gutenberg.
fn sanitize_and_paginate_html(raw_html: &str, max_chars: usize) -> Vec<String> {
    let body = strip_gutenberg_boilerplate(raw_html);
    let clean = sanitize_book_html(body);
    paginate_clean_html(&clean, max_chars)
}

/// Pagina HTML já limpo/sanitizado em blocos de aproximadamente `max_chars`
/// caracteres visíveis, sem quebrar parágrafos ou elementos de bloco.
fn paginate_clean_html(clean_html: &str, max_chars: usize) -> Vec<String> {
    let document = Html::parse_fragment(clean_html);
    let mut blocks = Vec::new();
    collect_children(document.tree.root().children(), &mut blocks);
    group_blocks(blocks, max_chars)
}

#[derive(Debug)]
struct Block {
    html: String,
    text_len: usize,
}

fn group_blocks(blocks: Vec<Block>, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut pages = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_len = 0usize;

    for block in blocks {
        if !current.is_empty() && current_len.saturating_add(block.text_len) > max_chars {
            pages.push(current.join("\n"));
            current.clear();
            current_len = 0;
        }
        current_len = current_len.saturating_add(block.text_len);
        current.push(block.html);
    }

    if !current.is_empty() {
        pages.push(current.join("\n"));
    }

    pages
}

fn is_block_element(name: &str) -> bool {
    matches!(
        name,
        "div"
            | "body"
            | "html"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "figure"
            | "figcaption"
            | "dl"
            | "dt"
            | "dd"
            | "hr"
    )
}

fn count_text_chars(text: &str) -> usize {
    let mut length = 0usize;
    let mut first = true;
    for word in text.split_whitespace() {
        if !first {
            length += 1;
        }
        length += word.chars().count();
        first = false;
    }
    length
}

fn flush_inline(inline_html: &mut String, inline_len: &mut usize, blocks: &mut Vec<Block>) {
    let content = inline_html.trim();
    if !content.is_empty()
        && (*inline_len > 0 || content.contains("<img") || content.contains("<br"))
    {
        blocks.push(Block {
            html: format!("<p>{content}</p>"),
            text_len: *inline_len,
        });
    }
    inline_html.clear();
    *inline_len = 0;
}

fn element_text_len<'a>(element: &ElementRef<'a>) -> usize {
    count_text_chars(&element.text().collect::<String>())
}

/// Percorre irmãos, agrupando conteúdo inline solto em parágrafos e mantendo
/// elementos de bloco (parágrafos, títulos, listas, tabelas...) como blocos
/// atômicos. `div` (e eventuais `body`/`html` de parsers) são desembrulhados
/// para que um wrapper não vire uma página gigante.
fn collect_children<'a, I>(children: I, blocks: &mut Vec<Block>)
where
    I: IntoIterator<Item = NodeRef<'a, Node>>,
{
    let mut inline_html = String::new();
    let mut inline_len = 0usize;

    for node in children {
        match node.value() {
            Node::Element(_) => {
                let Some(element) = ElementRef::wrap(node) else {
                    continue;
                };

                if is_block_element(element.value().name()) {
                    flush_inline(&mut inline_html, &mut inline_len, blocks);

                    if matches!(element.value().name(), "div" | "body" | "html") {
                        collect_children(node.children(), blocks);
                    } else {
                        let html = element.html();
                        if !html.trim().is_empty() {
                            blocks.push(Block {
                                html,
                                text_len: element_text_len(&element),
                            });
                        }
                    }
                } else {
                    let fragment = element.html();
                    if !fragment.trim().is_empty() {
                        let len = element_text_len(&element);
                        if len > 0 || fragment.contains("<img") || fragment.contains("<br") {
                            inline_len += len;
                            inline_html.push_str(&fragment);
                        }
                    }
                }
            }
            Node::Text(text) => {
                let fragment = escape_html(text);
                if fragment.trim().is_empty() {
                    if !inline_html.is_empty() {
                        inline_html.push(' ');
                    }
                } else {
                    inline_len += count_text_chars(text);
                    inline_html.push_str(&fragment);
                }
            }
            _ => {}
        }
    }

    flush_inline(&mut inline_html, &mut inline_len, blocks);
}

fn escape_html(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn split_plain_paragraph(paragraph: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for word in paragraph.split_whitespace() {
        let word_len = word.chars().count();
        if current_len > 0 && current_len + 1 + word_len > max_chars {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if current_len > 0 {
            current.push(' ');
            current_len += 1;
        }
        current.push_str(word);
        current_len += word_len;
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Converte texto puro do Gutenberg em páginas HTML (`<p>...</p>`), removendo
/// cabeçalho/rodapé, respeitando parágrafos separados por linhas em branco e
/// quebrando apenas parágrafos individualmente grandes em fronteiras de palavra.
fn paginate_plain_text(raw_text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let body = strip_gutenberg_boilerplate(raw_text);
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");

    let mut blocks = Vec::new();
    let mut paragraph = String::new();

    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if !paragraph.is_empty() {
                for chunk in split_plain_paragraph(&paragraph, max_chars) {
                    let text_len = chunk.chars().count();
                    blocks.push(Block {
                        html: format!("<p>{}</p>", escape_html(&chunk)),
                        text_len,
                    });
                }
                paragraph.clear();
            }
        } else {
            if !paragraph.is_empty() {
                paragraph.push(' ');
            }
            paragraph.push_str(line);
        }
    }

    if !paragraph.is_empty() {
        for chunk in split_plain_paragraph(&paragraph, max_chars) {
            let text_len = chunk.chars().count();
            blocks.push(Block {
                html: format!("<p>{}</p>", escape_html(&chunk)),
                text_len,
            });
        }
    }

    group_blocks(blocks, max_chars)
}

async fn read_body_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("Gutendex: erro ao ler a resposta: {error}"))
        })?;

        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidResponse(format!(
                "resposta do Gutendex excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    const SAMPLE_HTML: &str = r#"<!DOCTYPE html>
<html><head><title>Frankenstein</title><style>body { color: red; }</style></head>
<body>
<header><p>Project Gutenberg header before marker</p>
<span>*** START OF THE PROJECT GUTENBERG EBOOK FRANKENSTEIN ***</span></header>
<script>alert('xss')</script>
<iframe src="https://evil.example">conteúdo perigoso do iframe</iframe>
<style>.x { display: none; }</style>
<h1>Frankenstein</h1>
<p>First paragraph with <em>emphasis</em> and <a href="https://example.com">link</a> and <a href="javascript:alert(1)">bad link</a>.</p>
<p>Second paragraph &amp; entity with <strong>bold</strong>.</p>
<div class="wrapper"><p>Third paragraph inside wrapper.</p><p>Fourth paragraph inside wrapper with <img src="x" onerror="alert(1)">.</p></div>
<p>Fifth paragraph with enough text to force another page when the limit is small.</p>
<span>*** END OF THE PROJECT GUTENBERG EBOOK FRANKENSTEIN ***</span>
<footer>Project Gutenberg license after marker</footer>
</body></html>"#;

    const SAMPLE_TEXT: &str = r#"The Project Gutenberg eBook of Test
This header must disappear.

*** START OF THE PROJECT GUTENBERG EBOOK TEST ***

CHAPTER I

It was a dark and stormy night, and the rain fell in steady sheets over the old house.

Second paragraph with <unsafe> text & symbols.

*** END OF THE PROJECT GUTENBERG EBOOK TEST ***

License text after marker must disappear.
"#;

    async fn spawn_mock() -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let base = Arc::new(format!("http://{address}"));
        let app = Router::new().fallback(get(mock_gutendex)).with_state(base);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), handle)
    }

    fn book_json(
        _base: &str,
        id: u64,
        title: &str,
        formats: serde_json::Value,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "title": title,
            "authors": [{"name": "Mary Wollstonecraft Shelley"}],
            "subjects": ["Frankenstein (Fictitious character) -- Fiction", "Horror tales", "Science fiction", "Monsters -- Fiction", "Extra subject"],
            "languages": ["en"],
            "formats": formats
        })
    }

    async fn mock_gutendex(State(base): State<Arc<String>>, uri: Uri) -> Response {
        match uri.path() {
            "/books/" => {
                let query = uri.query().unwrap_or_default();
                if query.contains("search=frankenstein") {
                    Json(json!({
                        "count": 2,
                        "results": [
                            book_json(&base, 84, "Frankenstein; or, The modern Prometheus", json!({
                                "text/html": format!("{base}/content/84.html"),
                                "application/epub+zip": format!("{base}/download/84.epub"),
                                "image/jpeg": format!("{base}/covers/84.jpg")
                            })),
                            book_json(&base, 85, "Plain text book", json!({
                                "text/plain; charset=utf-8": format!("{base}/content/85.txt")
                            }))
                        ]
                    }))
                    .into_response()
                } else {
                    (StatusCode::BAD_REQUEST, "missing search query").into_response()
                }
            }
            "/books/84/" => Json(book_json(
                &base,
                84,
                "Frankenstein; or, The modern Prometheus",
                json!({
                    "text/html": format!("{base}/content/84.html"),
                    "application/epub+zip": format!("{base}/download/84.epub"),
                    "image/jpeg": format!("{base}/covers/84.jpg")
                }),
            ))
            .into_response(),
            "/books/85/" => Json(book_json(
                &base,
                85,
                "Plain text book",
                json!({
                    "text/plain; charset=utf-8": format!("{base}/content/85.txt"),
                    "application/epub+zip": format!("{base}/download/85.epub")
                }),
            ))
            .into_response(),
            "/books/999/" => (StatusCode::NOT_FOUND, "not found").into_response(),
            "/content/84.html" => (
                [(
                    reqwest::header::CONTENT_TYPE.as_str(),
                    "text/html; charset=utf-8",
                )],
                SAMPLE_HTML,
            )
                .into_response(),
            "/content/85.txt" => (
                [(
                    reqwest::header::CONTENT_TYPE.as_str(),
                    "text/plain; charset=utf-8",
                )],
                SAMPLE_TEXT,
            )
                .into_response(),
            _ => (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    }

    #[test]
    fn search_url_encodes_query() {
        let client = Client::builder().no_proxy().build().unwrap();
        let provider =
            GutendexProvider::with_base_url(client, "https://gutendex.com/books/").unwrap();
        let url = provider
            .search_url("frankenstein; or, the modern prometheus")
            .unwrap();
        assert_eq!(url.path(), "/books/");
        assert_eq!(
            provider.detail_url(84).unwrap().as_str(),
            "https://gutendex.com/books/84/"
        );
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![(
                "search".to_owned(),
                "frankenstein; or, the modern prometheus".to_owned()
            )]
        );
    }

    #[test]
    fn strips_boilerplate_and_dangerous_markup_from_html() {
        // O exemplo tem ~248 caracteres visíveis; com limite 100 os blocos são
        // agrupados em pelo menos três páginas sem quebrar parágrafos.
        let pages = sanitize_and_paginate_html(SAMPLE_HTML, 100);
        assert!(
            pages.len() >= 3,
            "expected multiple pages, got {}",
            pages.len()
        );
        let joined = pages.join("\n");

        assert!(joined.contains("<h1>Frankenstein</h1>"));
        assert!(joined.contains("First paragraph with <em>emphasis</em>"));
        assert!(joined.contains("href=\"https://example.com\""));
        assert!(joined.contains("Third paragraph inside wrapper."));
        assert!(joined.contains("Fifth paragraph"));

        for forbidden in [
            "Project Gutenberg header before marker",
            "Project Gutenberg license after marker",
            "alert('xss')",
            "conteúdo perigoso do iframe",
            "<script",
            "<style",
            "<iframe",
            "onerror",
            "javascript:",
            "src=\"x\"",
        ] {
            assert!(
                !joined.contains(forbidden),
                "conteúdo proibido encontrado: {forbidden}"
            );
        }
    }

    #[test]
    fn keeps_paragraphs_whole_while_grouping_pages() {
        let paragraph_a = "A".repeat(60);
        let paragraph_b = "B".repeat(60);
        let paragraph_c = "C".repeat(60);
        let clean =
            format!("<div><p>{paragraph_a}</p><p>{paragraph_b}</p></div><p>{paragraph_c}</p>");

        let pages = paginate_clean_html(&clean, 130);
        assert_eq!(pages.len(), 2);
        assert_eq!(
            pages[0],
            format!("<p>{paragraph_a}</p>\n<p>{paragraph_b}</p>")
        );
        assert_eq!(pages[1], format!("<p>{paragraph_c}</p>"));
    }

    #[test]
    fn plain_text_strips_boilerplate_escapes_html_and_splits_long_paragraphs() {
        let pages = paginate_plain_text(SAMPLE_TEXT, 80);
        assert!(
            pages.len() >= 3,
            "expected multiple pages, got {}",
            pages.len()
        );
        let joined = pages.join("\n");

        assert!(!joined.contains("This header must disappear"));
        assert!(!joined.contains("License text after marker"));
        assert!(!joined.contains("GUTENBERG"));
        assert!(joined.contains("<p>CHAPTER I</p>"));
        assert!(joined.contains("&lt;unsafe&gt;"));
        assert!(joined.contains("&amp; symbols"));
        assert!(!joined.contains("<unsafe>"));

        let long_text = format!(
            "*** START OF THE PROJECT GUTENBERG EBOOK X ***\n\n{}\n\n*** END OF THE PROJECT GUTENBERG EBOOK X ***",
            "word ".repeat(60)
        );
        let long_pages = paginate_plain_text(&long_text, 50);
        assert!(long_pages.len() >= 5);
        for page in &long_pages {
            let visible = page.trim_start_matches("<p>").trim_end_matches("</p>");
            assert!(
                visible.chars().count() <= 50,
                "página excedeu o limite: {page}"
            );
        }
    }

    #[test]
    fn chapter_and_id_parsers_validate_inputs() {
        assert_eq!(parse_book_id("gutendex:84").unwrap(), 84);
        assert_eq!(parse_book_id("84").unwrap(), 84);
        assert!(matches!(
            parse_book_id("gutendex:abc"),
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_book_id("gutendex:84:html"),
            Err(MythraError::InvalidInput(_))
        ));

        assert_eq!(
            parse_chapter_id("gutendex:84:html").unwrap(),
            (84, ChapterKind::Html)
        );
        assert_eq!(
            parse_chapter_id("gutendex:84:EPUB").unwrap(),
            (84, ChapterKind::Epub)
        );
        assert!(matches!(
            parse_chapter_id("gutendex:84:pdf"),
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_chapter_id("84"),
            Err(MythraError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn search_details_chapters_and_pages_against_mock() {
        let (base, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = GutendexProvider::with_base_url(client, &format!("{base}/books")).unwrap();

        // MetadataProvider::search
        let items = MetadataProvider::search(&provider, "frankenstein", Some(MediaType::Book))
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        let first = &items[0];
        assert_eq!(first.id, "gutendex:84");
        assert_eq!(first.media_type, MediaType::Book);
        assert_eq!(first.provider_id, "gutendex");
        assert_eq!(first.title, "Frankenstein; or, The modern Prometheus");
        assert_eq!(
            first.poster_url.as_deref(),
            Some(format!("{base}/covers/84.jpg").as_str())
        );
        assert_eq!(
            first.external_ids.get("gutendex").map(String::as_str),
            Some("84")
        );
        let synopsis = first.synopsis.as_deref().unwrap();
        assert!(synopsis.contains("Autores: Mary Wollstonecraft Shelley"));
        assert!(synopsis.contains("Assuntos:"));
        assert!(synopsis.contains("(+1)"));
        assert!(synopsis.contains("Idiomas: en"));
        assert!(items[1].poster_url.is_none());

        assert!(matches!(
            MetadataProvider::search(&provider, "frankenstein", Some(MediaType::Movie)).await,
            Err(MythraError::UnsupportedMediaType(_))
        ));
        assert!(matches!(
            MetadataProvider::search(&provider, "   ", None).await,
            Err(MythraError::InvalidInput(_))
        ));

        // ReadingProvider::search
        let reading_items = ReadingProvider::search(&provider, "frankenstein")
            .await
            .unwrap();
        assert_eq!(reading_items.len(), 2);

        // detalhes
        let details = MetadataProvider::get_details(&provider, "gutendex:84")
            .await
            .unwrap();
        assert_eq!(details.title, "Frankenstein; or, The modern Prometheus");
        assert!(matches!(
            MetadataProvider::get_details(&provider, "gutendex:999").await,
            Err(MythraError::NotFound(_))
        ));

        // capítulos: HTML + EPUB no livro 84, texto + EPUB no livro 85
        let chapters = ReadingProvider::get_chapters(&provider, "gutendex:84")
            .await
            .unwrap();
        assert_eq!(chapters.len(), 2);
        match &chapters[0] {
            ContentUnit::Chapter {
                id,
                number,
                title,
                download_url,
                ..
            } => {
                assert_eq!(id, "gutendex:84:html");
                assert_eq!(*number, 1.0);
                assert_eq!(title, "Texto completo");
                assert!(download_url.is_none());
            }
            other => panic!("esperava capítulo, recebeu {other:?}"),
        }
        match &chapters[1] {
            ContentUnit::Chapter {
                id,
                number,
                title,
                download_url,
                ..
            } => {
                assert_eq!(id, "gutendex:84:epub");
                assert_eq!(*number, 2.0);
                assert_eq!(title, "Baixar EPUB");
                assert_eq!(
                    download_url.as_deref(),
                    Some(format!("{base}/download/84.epub").as_str())
                );
            }
            other => panic!("esperava unidade EPUB, recebeu {other:?}"),
        }

        // páginas HTML: sanitizadas, sem boilerplate, 1-based, conteúdo em `content`
        let pages = ReadingProvider::get_pages(&provider, "gutendex:84:html")
            .await
            .unwrap();
        // O HTML de teste tem ~250 caracteres visíveis: cabe em uma página de
        // 3.500. A paginação em múltiplas páginas é coberta pelos testes das
        // funções puras com limites menores.
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].index, 1);
        for page in &pages {
            assert!(page.image_url.is_empty());
            assert!(page.headers.is_empty());
            let content = page.content.as_deref().expect("página deve ter content");
            assert!(!content.is_empty());
            assert!(!content.contains("<script"));
            assert!(!content.contains("Project Gutenberg header"));
        }
        let all_html: String = pages
            .iter()
            .filter_map(|page| page.content.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_html.contains("<h1>Frankenstein</h1>"));
        assert!(all_html.contains("Fifth paragraph"));

        // EPUB é unidade de download, não capítulo paginável
        assert!(matches!(
            ReadingProvider::get_pages(&provider, "gutendex:84:epub").await,
            Err(MythraError::UnsupportedMediaType(_))
        ));

        // livro só com texto puro: fallback para `:html` gerando parágrafos escapados
        let text_pages = ReadingProvider::get_pages(&provider, "gutendex:85:html")
            .await
            .unwrap();
        assert_eq!(text_pages.len(), 1);
        assert_eq!(text_pages[0].index, 1);
        let joined_text: String = text_pages
            .iter()
            .filter_map(|page| page.content.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined_text.contains("<p>CHAPTER I</p>"));
        assert!(joined_text.contains("&lt;unsafe&gt;"));
        assert!(!joined_text.contains("License text after marker"));
        assert!(!joined_text.contains("This header must disappear"));

        server.abort();
    }
}
