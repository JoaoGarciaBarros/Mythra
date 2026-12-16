//! Proxy HTTP do Mythra para vídeo, playlists HLS e imagens de leitura.
//!
//! O proxy existe para resolver três problemas práticos de clientes locais
//! (navegador/Tauri/WebView):
//!
//! 1. **CORS** — adiciona cabeçalhos permissivos às respostas.
//! 2. **Headers anti-hotlink** — injeta `Referer`, `User-Agent`, `Origin` etc.
//! 3. **HLS** — reescreve `.m3u8` para que segmentos, sub-playlists e chaves
//!    AES-128 continuem passando pelo proxy com os mesmos headers.

pub mod hls_proxy;

pub use hls_proxy::{proxy_handler, rewrite_playlist, router, ProxyState};
