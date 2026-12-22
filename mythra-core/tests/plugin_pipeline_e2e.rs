//! Teste E2E do pipeline completo de plugins (sem mocks internos):
//! site HTML mock com busca relativa -> detalhes -> episódios -> página com
//! iframe -> script inline com `.m3u8` protegido por Referer/User-Agent ->
//! playlist/segmento entregues pelo proxy HLS do mythra-core.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use mythra_core::models::MediaType;
use mythra_core::plugins::{PluginCapability, PluginManager};
use mythra_core::proxy::hls_proxy::{self, ProxyState};
use mythra_core::{build_proxy_client, ProviderRegistry};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

const UA: &str = "MythraPluginE2E/1.0";

#[derive(Clone)]
struct MockSite {
    base: Arc<String>,
}

fn headers_ok(headers: &HeaderMap, state: &MockSite) -> bool {
    let expected_referer = format!("{}/", state.base.as_str());
    headers.get("referer").and_then(|value| value.to_str().ok()) == Some(expected_referer.as_str())
        && headers
            .get("user-agent")
            .and_then(|value| value.to_str().ok())
            == Some(UA)
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        "Referer/User-Agent obrigatórios ausentes",
    )
        .into_response()
}

async fn site_search(
    State(state): State<MockSite>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    if query.get("q").map(String::as_str) != Some("hero") {
        return (StatusCode::BAD_REQUEST, "consulta inesperada").into_response();
    }
    (
        [("content-type", "text/html; charset=utf-8")],
        r#"<!doctype html><html><body>
            <a class="card" href="/title/abc"><span class="title">Hero Test</span></a>
        </body></html>"#,
    )
        .into_response()
}

async fn site_details(
    State(state): State<MockSite>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    if id != "abc" {
        return (StatusCode::NOT_FOUND, "título não encontrado").into_response();
    }
    (
        [("content-type", "text/html; charset=utf-8")],
        r#"<!doctype html><html><body>
            <main class="title" data-id="abc">
                <h1>Hero Test</h1>
                <p class="synopsis">Sinopse de teste do site mock.</p>
            </main>
        </body></html>"#,
    )
        .into_response()
}

async fn site_episodes(
    State(state): State<MockSite>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    if id != "abc" {
        return (StatusCode::NOT_FOUND, "episódios não encontrados").into_response();
    }
    (
        [("content-type", "text/html; charset=utf-8")],
        r#"<!doctype html><html><body>
            <ul>
                <li class="ep" data-id="ep-1" data-season="1" data-number="1">
                    <a href="/watch/ep-1">Episódio 1</a>
                </li>
            </ul>
        </body></html>"#,
    )
        .into_response()
}

async fn site_watch(
    State(state): State<MockSite>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    if id != "ep-1" {
        return (StatusCode::NOT_FOUND, "episódio não encontrado").into_response();
    }
    (
        [("content-type", "text/html; charset=utf-8")],
        r#"<!doctype html><html><body>
            <iframe src="/embed/ep-1"></iframe>
        </body></html>"#,
    )
        .into_response()
}

async fn site_embed(
    State(state): State<MockSite>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    if id != "ep-1" {
        return (StatusCode::NOT_FOUND, "embed não encontrado").into_response();
    }
    (
        [("content-type", "text/html; charset=utf-8")],
        r#"<!doctype html><html><body>
            <script>
                window.__PLAYER__ = {
                    "sources": [
                        {"file": "\/hls\/master.m3u8?token=abc", "type": "application/x-mpegURL"}
                    ]
                };
            </script>
        </body></html>"#,
    )
        .into_response()
}

async fn site_empty(State(state): State<MockSite>, headers: HeaderMap) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    (
        [("content-type", "text/html; charset=utf-8")],
        r#"<!doctype html><html><body><p>Sem player configurado.</p></body></html>"#,
    )
        .into_response()
}

async fn site_master(State(state): State<MockSite>, headers: HeaderMap) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    (
        [("content-type", "application/vnd.apple.mpegurl")],
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:2.0,\nseg.ts\n#EXT-X-ENDLIST\n",
    )
        .into_response()
}

async fn site_key(State(state): State<MockSite>, headers: HeaderMap) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    (
        [("content-type", "application/octet-stream")],
        vec![9u8, 8, 7, 6],
    )
        .into_response()
}

async fn site_segment(State(state): State<MockSite>, headers: HeaderMap) -> Response {
    if !headers_ok(&headers, &state) {
        return forbidden();
    }
    ([("content-type", "video/mp2t")], vec![1u8, 2, 3, 4]).into_response()
}

async fn spawn(router: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{address}"), handle)
}

fn e2e_manifest(base: &str) -> Value {
    json!({
        "id": "e2e-html-stream",
        "name": "E2E HTML Stream",
        "version": "1.0.0",
        "author": "Mythra Tests",
        "description": "Plugin HTML/JS de teste E2E",
        "capabilities": ["catalog", "stream"],
        "media_types": ["series"],
        "default_media_type": "series",
        "base_url": base,
        "headers": { "User-Agent": UA },
        "endpoints": {
            "search": {
                "url_template": "/search?q={query}",
                "extractor": {
                    "type": "html_css",
                    "item_selector": "a.card",
                    "fields": {
                        "id": { "selector": "a.card", "attribute": "href" },
                        "title": { "selector": ".title" }
                    }
                }
            },
            "details": {
                "url_template": "{base_url}{id}",
                "extractor": {
                    "type": "html_css",
                    "item_selector": "main.title",
                    "fields": {
                        "id": { "selector": "main.title", "attribute": "data-id" },
                        "title": { "selector": "h1" },
                        "synopsis": { "selector": ".synopsis" }
                    }
                }
            },
            "episodes": {
                "url_template": "/title/{media_id}/episodes",
                "extractor": {
                    "type": "html_css",
                    "item_selector": "li.ep",
                    "fields": {
                        "id": { "selector": "li.ep", "attribute": "data-id" },
                        "title": { "selector": "a" },
                        "season": { "selector": "li.ep", "attribute": "data-season" },
                        "number": { "selector": "li.ep", "attribute": "data-number" }
                    }
                }
            },
            "streams": {
                "url_template": "/watch/{unit_id}",
                "extractor": {
                    "type": "html_css",
                    "item_selector": "iframe",
                    "fields": {
                        "url": { "selector": "iframe", "attribute": "src" }
                    }
                }
            }
        }
    })
}

fn extract_uri_attribute(line: &str) -> Option<String> {
    let start = line.find("URI=\"")? + 5;
    let end = line[start..].find('"')? + start;
    Some(line[start..end].to_owned())
}

#[tokio::test]
async fn plugin_pipeline_reaches_hls_proxy_with_embed_script_and_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site_address = listener.local_addr().unwrap();
    let site_base = format!("http://{site_address}");
    let site_state = MockSite {
        base: Arc::new(site_base.clone()),
    };
    let site_router = Router::new()
        .route("/search", get(site_search))
        .route("/title/{id}", get(site_details))
        .route("/title/{id}/episodes", get(site_episodes))
        .route("/watch/{id}", get(site_watch))
        .route("/embed/{id}", get(site_embed))
        .route("/empty", get(site_empty))
        .route("/hls/master.m3u8", get(site_master))
        .route("/hls/key.bin", get(site_key))
        .route("/hls/seg.ts", get(site_segment))
        .with_state(site_state);
    let site_task = tokio::spawn(async move {
        let _ = axum::serve(listener, site_router).await;
    });

    let directory = tempfile::tempdir().unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
    let manager = PluginManager::load(directory.path(), Arc::clone(&registry), client.clone())
        .await
        .unwrap();

    let info = manager
        .install_from_json(&e2e_manifest(&site_base).to_string())
        .await
        .unwrap();
    assert_eq!(info.id, "e2e-html-stream");
    // Aliases de capacidade (`catalog`/`stream`) são normalizados.
    assert_eq!(
        info.capabilities,
        vec![PluginCapability::Metadata, PluginCapability::Video]
    );

    let snapshot = registry.read().await.clone();

    // `media_types: ["series"]` restringe a busca a séries.
    let movie_results = snapshot
        .search_filtered(
            "hero",
            Some(MediaType::Movie),
            Some(&["e2e-html-stream".to_owned()]),
        )
        .await
        .unwrap();
    assert!(movie_results.is_empty());

    let items = snapshot
        .search_filtered(
            "hero",
            Some(MediaType::Series),
            Some(&["e2e-html-stream".to_owned()]),
        )
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "/title/abc");
    assert_eq!(items[0].title, "Hero Test");

    // Ponte Catálogo → Stream: plugin tem capacidade de stream, então o
    // próprio item resolvido nos detalhes é a fonte reproduzível.
    let resolution = snapshot
        .resolve_sources("e2e-html-stream", &items[0].id, None)
        .await
        .unwrap();
    assert!(!resolution.catalog_only);
    assert_eq!(resolution.item.id, "abc");
    assert_eq!(resolution.sources.len(), 1);
    let source = &resolution.sources[0];
    assert_eq!(source.provider_id, "e2e-html-stream");
    assert_eq!(source.media.id, "abc");

    let episodes = snapshot
        .get_episodes("e2e-html-stream", &source.media.id)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0].id(), "ep-1");

    let streams = snapshot
        .get_streams("e2e-html-stream", episodes[0].id())
        .await
        .unwrap();
    assert_eq!(streams.len(), 1);
    let stream = &streams[0];
    assert_eq!(stream.url, format!("{site_base}/hls/master.m3u8?token=abc"));
    assert_eq!(stream.format, mythra_core::models::StreamFormat::Hls);
    assert_eq!(
        stream.headers.get("user-agent").map(String::as_str),
        Some(UA)
    );
    assert_eq!(
        stream.headers.get("referer").map(String::as_str),
        Some(format!("{site_base}/").as_str())
    );

    // Proxy HLS real: baixa o manifesto com os headers da fonte e reescreve
    // chave/segmento relativos preservando os headers.
    let proxy_router = hls_proxy::router(
        ProxyState::new(build_proxy_client().unwrap()).with_private_targets_allowed(true),
    );
    let (proxy_base, proxy_task) = spawn(proxy_router).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let headers_json = serde_json::to_string(&stream.headers).unwrap();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("url", &stream.url);
    query.append_pair("headers", &headers_json);

    let manifest_response = client
        .get(format!("{proxy_base}/proxy?{}", query.finish()))
        .send()
        .await
        .unwrap();
    assert_eq!(manifest_response.status(), StatusCode::OK);
    assert!(manifest_response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("mpegurl")));
    let playlist = manifest_response.text().await.unwrap();
    assert!(playlist.starts_with("#EXTM3U"));
    let lines: Vec<&str> = playlist.lines().collect();
    let key_proxy_url = extract_uri_attribute(lines[1]).expect("URI da chave reescrito");
    assert!(key_proxy_url.starts_with("/proxy?"));
    let segment_proxy_url = lines[3].to_owned();
    assert!(segment_proxy_url.starts_with("/proxy?"));

    let key_response = client
        .get(format!("{proxy_base}{key_proxy_url}"))
        .send()
        .await
        .unwrap();
    assert_eq!(key_response.status(), StatusCode::OK);
    assert_eq!(
        key_response.bytes().await.unwrap().as_ref(),
        &[9u8, 8, 7, 6]
    );

    let segment_response = client
        .get(format!("{proxy_base}{segment_proxy_url}"))
        .send()
        .await
        .unwrap();
    assert_eq!(segment_response.status(), StatusCode::OK);
    assert_eq!(
        segment_response.bytes().await.unwrap().as_ref(),
        &[1u8, 2, 3, 4]
    );

    // Diagnóstico ponta a ponta pelo manager: todas as etapas OK, incluindo proxy.
    let diagnosis = manager
        .diagnose_plugin("e2e-html-stream", Some("hero"), Some(MediaType::Series), false)
        .await
        .unwrap();
    assert!(diagnosis.ok, "diagnóstico falhou: {:?}", diagnosis);
    assert!(diagnosis.failed_stage.is_none());
    let stages: Vec<&str> = diagnosis
        .steps
        .iter()
        .map(|step| step.stage.as_str())
        .collect();
    assert_eq!(
        stages,
        vec!["search", "details", "episodes", "streams", "proxy"]
    );
    assert!(diagnosis.steps.iter().all(|step| step.ok));
    assert_eq!(diagnosis.steps[4].http_status, Some(200));

    // Erro claro quando o seletor de stream está vazio.
    let mut empty_manifest = e2e_manifest(&site_base);
    empty_manifest["id"] = json!("e2e-empty-stream");
    empty_manifest["name"] = json!("E2E Empty Stream");
    empty_manifest["endpoints"]["streams"]["url_template"] = json!("/empty");
    manager
        .install_from_json(&empty_manifest.to_string())
        .await
        .unwrap();
    let snapshot = registry.read().await.clone();
    let error = snapshot
        .get_streams("e2e-empty-stream", "ep-1")
        .await
        .expect_err("seletor vazio deveria gerar erro claro");
    let message = error.to_string();
    assert!(message.contains("Plugin 'e2e-empty-stream'"), "{message}");
    assert!(
        message.contains("stream") && message.contains("seletor vazio"),
        "{message}"
    );

    proxy_task.abort();
    site_task.abort();
}
