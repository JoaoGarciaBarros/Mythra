//! Implementações de provedores incluídas no núcleo.
//!
//! * [`CinemetaProvider`] - metadados públicos de filmes e séries (fallback).
//! * [`TmdbProvider`] - catálogo oficial TMDB de filmes e séries.
//! * [`GutendexProvider`] - metadados e leitura de livros do Project Gutenberg
//!   (HTML/texto paginado + download EPUB).
//! * [`AniListProvider`] - metadados de animes, mangás e novels via GraphQL.

pub mod anilist;
pub mod cinemeta;
pub mod gutendex;
pub mod tmdb;

pub use anilist::AniListProvider;
pub use cinemeta::CinemetaProvider;
pub use gutendex::GutendexProvider;
pub use tmdb::TmdbProvider;
