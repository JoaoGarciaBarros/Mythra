//! E2E do modelo Catalog-First por nicho:
//! busca global só em catálogos (TMDB) -> detalhes enriquecem `imdb_id` via
//! `external_ids` -> extensão com `requires_ids`/templates por `{tmdb_id}` e
//! `{imdb_id}` resolve streams direto por ID, sem executar busca textual.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use mythra_core::models::MediaType;
use mythra_core::plugins::PluginManager;
use mythra_core::providers::TmdbProvider;
use mythra_core::ProviderRegistry;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

async fn spawn_router(router: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{address}"), handle)
}

async fn tmdb_mock(uri: Uri) -> Response {
    match uri.path() {
        "/search/movie" => Json(json!({
            "results": [{
                "id": 550,
                "title": "Clube da Luta",
                "original_title": "Fight Club",
                "overview": "Um homem insone conhece Tyler.",
                "poster_path": "/p.jpg",
                "backdrop_path": "/b.jpg",
                "release_date": "1999-10-15",
                "vote_average": 8.4
            }]
        }))
        .into_response(),
        "/search/tv" => Json(json!({
            "results": [{
                "id": 1399,
                "name": "A Guerra dos Tronos",
                "original_name": "Game of Thrones",
                "overview": "Nobres disputam o trono.",
                "poster_path": "/tv.jpg",
                "backdrop_path": "/tv-b.jpg",
                "first_air_date": "2011-04-17",
                "vote_average": 8.2
            }]
        }))
        .into_response(),
        "/movie/550" => Json(json!({
            "id": 550,
            "title": "Clube da Luta",
            "original_title": "Fight Club",
            "overview": "Um homem insone conhece Tyler.",
            "poster_path": "/p.jpg",
            "backdrop_path": "/b.jpg",
            "release_date": "1999-10-15",
            "vote_average": 8.4,
            "external_ids": {"imdb_id": "tt0137523"},
            "alternative_titles": {
                "titles": [{"iso_3166_1": "PT", "title": "Clube de Combate"}]
            }
        }))
        .into_response(),
        "/tv/1399" => Json(json!({
            "id": 1399,
            "name": "A Guerra dos Tronos",
            "original_name": "Game of Thrones",
            "overview": "Nobres disputam o trono.",
            "poster_path": "/tv.jpg",
            "backdrop_path": "/tv-b.jpg",
            "first_air_date": "2011-04-17",
            "vote_average": 8.2,
            "external_ids": {"imdb_id": "tt0944947"},
            "alternative_titles": {"results": [{"iso_3166_1": "US", "title": "Game of Thrones"}]},
            "seasons": [{"season_number": 1}]
        }))
        .into_response(),
        "/tv/1399/season/1" => Json(json!({
            "episodes": [
                {
                    "episode_number": 1,
                    "season_number": 1,
                    "name": "O Inverno Está Chegando",
                    "overview": "Ned aceita ser a Mão do Rei.",
                    "still_path": "/still1.jpg",
                    "air_date": "2011-04-17"
                },
                {
                    "episode_number": 2,
                    "season_number": 1,
                    "name": "A Estrada Real",
                    "overview": "Catelyn investiga.",
                    "still_path": "/still2.jpg",
                    "air_date": "2011-04-24"
                }
            ]
        }))
        .into_response(),
        _ => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

#[derive(Clone, Default)]
struct PluginMockState {
    search_calls: Arc<AtomicUsize>,
}

async fn plugin_search(State(state): State<PluginMockState>) -> Response {
    state.search_calls.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "results": [{
            "id": "plugin-item-550",
            "title": "Clube da Luta",
            "type": "movie"
        }]
    }))
    .into_response()
}

async fn plugin_details(Path(id): Path<String>) -> Response {
    Json(json!({
        "id": id,
        "title": "Clube da Luta",
        "type": "movie"
    }))
    .into_response()
}

async fn plugin_episodes() -> Response {
    Json(json!({"episodes": []})).into_response()
}

async fn plugin_stream(
    Path((media_type, tmdb_id, imdb_id, season, episode)): Path<(
        String,
        String,
        String,
        String,
        String,
    )>,
) -> Response {
    if tmdb_id.is_empty() || imdb_id.is_empty() || !imdb_id.starts_with("tt") {
        return (StatusCode::BAD_REQUEST, "IDs canônicos ausentes").into_response();
    }
    Json(json!({
        "streams": [{
            "url": format!(
                "https://cdn.example/{media_type}/{tmdb_id}/{imdb_id}/{season}/{episode}.m3u8"
            ),
            "quality": "1080p"
        }]
    }))
    .into_response()
}

fn direct_plugin_manifest(plugin_base: &str) -> Value {
    json!({
        "id": "direct-movies",
        "name": "Direct Movies",
        "version": "1.0.0",
        "author": "Mythra Tests",
        "description": "Extensão de stream com resolução direta por tmdb_id/imdb_id",
        "capabilities": ["metadata", "video"],
        "media_types": ["movie", "series"],
        "default_media_type": "movie",
        "requires_ids": ["tmdb_id", "imdb_id"],
        "endpoints": {
            "search": {
                "url_template": format!("{plugin_base}/plugin/search?q={{query}}"),
                "extractor": {
                    "type": "json_path",
                    "root_path": "/results",
                    "fields": {
                        "id": "id",
                        "title": "title",
                        "media_type": "type"
                    }
                }
            },
            "details": {
                "url_template": format!("{plugin_base}/plugin/details/{{id}}"),
                "extractor": {
                    "type": "json_path",
                    "root_path": "",
                    "fields": {
                        "id": "id",
                        "title": "title",
                        "media_type": "type"
                    }
                }
            },
            "episodes": {
                "url_template": format!("{plugin_base}/plugin/episodes/{{id}}"),
                "extractor": {
                    "type": "json_path",
                    "root_path": "/episodes",
                    "fields": { "id": "id", "title": "title", "season": "season", "number": "number" }
                }
            },
            "streams": {
                "url_template": format!(
                    "{plugin_base}/plugin/stream/{{media_type}}/{{tmdb_id}}/{{imdb_id}}/{{season}}/{{episode}}"
                ),
                "extractor": {
                    "type": "json_path",
                    "root_path": "/streams",
                    "fields": { "url": "url", "quality": "quality" }
                }
            }
        }
    })
}

#[tokio::test]
async fn catalog_first_search_enriches_tmdb_and_resolves_direct_plugin_without_search() {
    let tmdb_task = {
        let router = Router::new().fallback(get(tmdb_mock));
        spawn_router(router).await
    };
    let (tmdb_base, tmdb_server) = tmdb_task;

    let plugin_state = PluginMockState::default();
    let (plugin_base, plugin_server) = {
        let router = Router::new()
            .route("/plugin/search", get(plugin_search))
            .route("/plugin/details/{id}", get(plugin_details))
            .route("/plugin/episodes/{id}", get(plugin_episodes))
            .route(
                "/plugin/stream/{media_type}/{tmdb_id}/{imdb_id}/{season}/{episode}",
                get(plugin_stream),
            )
            .with_state(plugin_state.clone());
        spawn_router(router).await
    };

    let client = Client::builder().no_proxy().build().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
    {
        let mut guard = registry.write().await;
        guard.register_metadata(Arc::new(
            TmdbProvider::with_base_url_and_credential(
                client.clone(),
                &tmdb_base,
                Some("test-key".into()),
            )
            .unwrap(),
        ));
    }
    let manager = PluginManager::load(directory.path(), Arc::clone(&registry), client.clone())
        .await
        .unwrap();
    manager
        .install_from_json(&direct_plugin_manifest(&plugin_base).to_string())
        .await
        .unwrap();

    let snapshot = registry.read().await.clone();

    // 1. Busca global consulta apenas o catálogo TMDB; a extensão externa
    //    (mesmo declarando metadados) não é chamada.
    let search = snapshot
        .search("fight club", Some(MediaType::Movie))
        .await
        .unwrap();
    assert_eq!(search.len(), 1);
    assert_eq!(search[0].provider_id, "tmdb");
    assert_eq!(search[0].id, "tmdb:550");
    assert_eq!(search[0].tmdb_id.as_deref(), Some("550"));
    assert_eq!(search[0].rating, Some(8.4));
    assert_eq!(
        plugin_state.search_calls.load(Ordering::SeqCst),
        0,
        "busca global não pode acionar busca textual da extensão"
    );

    // 2. Detalhes do TMDB enriquecem imdb_id via external_ids.
    let details = snapshot.get_details("tmdb", "tmdb:550").await.unwrap();
    assert_eq!(details.tmdb_id.as_deref(), Some("550"));
    assert_eq!(details.imdb_id.as_deref(), Some("tt0137523"));
    assert_eq!(
        details.external_ids.get("imdb").map(String::as_str),
        Some("tt0137523")
    );
    assert!(details
        .alternative_titles
        .iter()
        .any(|title| title == "Fight Club"));

    // 3. Resolução tardia: candidato direto sem busca textual na extensão.
    let resolution = snapshot
        .resolve_sources("tmdb", "tmdb:550", None)
        .await
        .unwrap();
    assert_eq!(resolution.item.imdb_id.as_deref(), Some("tt0137523"));
    assert_eq!(resolution.sources.len(), 1);
    let source = &resolution.sources[0];
    assert_eq!(source.provider_id, "direct-movies");
    assert!(source.media.id.starts_with("direct:tmdb:tmdb:550"));
    assert_eq!(source.media.tmdb_id.as_deref(), Some("550"));
    assert_eq!(source.media.imdb_id.as_deref(), Some("tt0137523"));
    assert_eq!(
        plugin_state.search_calls.load(Ordering::SeqCst),
        0,
        "resolução direta não pode executar busca textual no plugin"
    );

    // 4. Filme: unidade sintética e stream direto com {tmdb_id}/{imdb_id}.
    let episodes = snapshot
        .get_episodes("direct-movies", &source.media.id)
        .await
        .unwrap();
    assert_eq!(episodes.len(), 1);
    match &episodes[0] {
        mythra_core::models::ContentUnit::Episode { title, .. } => {
            assert_eq!(title, "Clube da Luta");
        }
        other => panic!("esperava episódio, recebeu {other:?}"),
    }
    let streams = snapshot
        .get_streams("direct-movies", episodes[0].id())
        .await
        .unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(
        streams[0].url,
        "https://cdn.example/movie/550/tt0137523/1/1.m3u8"
    );

    // 5. Série: episódios reais do TMDB + stream direto por temporada/episódio.
    let catalog_episodes = snapshot.get_episodes("tmdb", "tmdb:tv:1399").await.unwrap();
    assert_eq!(catalog_episodes.len(), 2);
    let series_resolution = snapshot
        .resolve_sources("tmdb", "tmdb:tv:1399", None)
        .await
        .unwrap();
    assert_eq!(series_resolution.item.imdb_id.as_deref(), Some("tt0944947"));
    let series_source = &series_resolution.sources[0];
    assert_eq!(series_source.provider_id, "direct-movies");
    let series_episodes = snapshot
        .get_episodes("direct-movies", &series_source.media.id)
        .await
        .unwrap();
    assert_eq!(series_episodes.len(), 2);
    match &series_episodes[0] {
        mythra_core::models::ContentUnit::Episode {
            season,
            number,
            title,
            synopsis,
            thumbnail_url,
            ..
        } => {
            assert_eq!(title, "O Inverno Está Chegando");
            assert_eq!(*season, 1);
            assert_eq!(*number, 1.0);
            assert_eq!(synopsis.as_deref(), Some("Ned aceita ser a Mão do Rei."));
            assert_eq!(
                thumbnail_url.as_deref(),
                Some("https://image.tmdb.org/t/p/w300/still1.jpg")
            );
        }
        other => panic!("esperava episódio, recebeu {other:?}"),
    }
    let series_streams = snapshot
        .get_streams("direct-movies", series_episodes[0].id())
        .await
        .unwrap();
    assert_eq!(
        series_streams[0].url,
        "https://cdn.example/series/1399/tt0944947/1/1.m3u8"
    );
    let episode_two_streams = snapshot
        .get_streams("direct-movies", series_episodes[1].id())
        .await
        .unwrap();
    assert_eq!(
        episode_two_streams[0].url,
        "https://cdn.example/series/1399/tt0944947/1/2.m3u8"
    );

    assert_eq!(
        plugin_state.search_calls.load(Ordering::SeqCst),
        0,
        "nenhuma etapa pode ter executado busca textual no plugin direto"
    );

    plugin_server.abort();
    tmdb_server.abort();
}
