import assert from "node:assert/strict";
import { createServer } from "vite";
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";

const server = await createServer({
  server: { middlewareMode: true },
  appType: "custom",
  logLevel: "error",
});

try {
  const module = await server.ssrLoadModule("/src/components/VideoPlayer.tsx");
  const VideoPlayer = module.default;
  assert.equal(typeof VideoPlayer, "function");

  const embedHtml = renderToStaticMarkup(
    React.createElement(VideoPlayer, {
      title: "Teste embed",
      streams: [
        {
          url: "https://player.example/embed/serie/1399/1/1",
          quality: "embed",
          format: "hls",
          kind: "embed",
        },
        {
          url: "https://cdn.example/direto.m3u8",
          quality: "1080p",
          format: "hls",
          kind: "hls",
        },
      ],
    }),
  );

  assert.match(embedHtml, /<iframe/);
  assert.match(
    embedHtml,
    /sandbox="allow-scripts allow-same-origin allow-forms allow-presentation allow-top-navigation-by-user-activation"/,
  );
  assert.doesNotMatch(embedHtml, /allow-popups/);
  assert.doesNotMatch(embedHtml, /allow-top-navigation(?!-by-user-activation)/);
  assert.match(embedHtml, /allowfullscreen/i);
  assert.match(embedHtml, /referrerpolicy="origin"/i);
  assert.match(embedHtml, /h-full w-full border-0/);
  assert.match(embedHtml, /Trocar espelho/);
  assert.doesNotMatch(embedHtml, /<video/);

  const unsandboxedEmbedHtml = renderToStaticMarkup(
    React.createElement(VideoPlayer, {
      title: "Teste embed sem sandbox",
      streams: [
        {
          url: "https://autoembed.example/embed/movie/550",
          quality: "embed",
          format: "hls",
          kind: "embed",
          allow_unsandboxed: true,
        },
        {
          url: "https://vidlink.example/movie/550",
          quality: "embed",
          format: "hls",
          kind: "embed",
        },
      ],
    }),
  );
  assert.match(unsandboxedEmbedHtml, /<iframe/);
  assert.doesNotMatch(unsandboxedEmbedHtml, /sandbox=/);
  assert.match(unsandboxedEmbedHtml, /allowfullscreen/i);
  assert.match(unsandboxedEmbedHtml, /referrerpolicy="origin"/i);
  assert.match(unsandboxedEmbedHtml, /Trocar espelho/);
  assert.match(unsandboxedEmbedHtml, /sem sandbox/i);
  assert.doesNotMatch(unsandboxedEmbedHtml, /<video/);

  const magnetUrl =
    "magnet:?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01";
  const magnetHtml = renderToStaticMarkup(
    React.createElement(VideoPlayer, {
      title: "Teste magnet",
      streams: [
        {
          url: magnetUrl,
          quality: "Torrentio 1080p",
          format: "mp4",
          kind: "magnet",
        },
      ],
    }),
  );

  assert.doesNotMatch(magnetHtml, /<video/);
  assert.match(magnetHtml, /Copiar Magnet Link/);
  assert.match(magnetHtml, /Abrir em cliente Torrent externo/);
  assert.match(magnetHtml, /href="magnet:\?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01"/);

  const selectorModule = await server.ssrLoadModule("/src/components/SourceSelector.tsx");
  const SourceSelector = selectorModule.default;
  const buildMirrorOptions = selectorModule.buildMirrorOptions;
  const selectorOptions = buildMirrorOptions(
    [
      {
        plugin_id: "niche-movies-series-en",
        plugin_name: "Filmes & Séries EN",
        mirror_id: "vidlink",
        mirror_name: "vidlink",
        status: "ok",
        validation_status: "validated",
        reason: "Retornou 1 fonte(s)",
      },
      {
        plugin_id: "niche-movies-series-en",
        plugin_name: "Filmes & Séries EN",
        mirror_id: "vidfast",
        mirror_name: "vidfast",
        status: "skipped",
        validation_status: "pending",
        reason: "Não consultado: espelho 'vidlink' selecionado manualmente",
      },
    ],
    [],
  );
  assert.equal(selectorOptions.length, 2);
  const selectorHtml = renderToStaticMarkup(
    React.createElement(SourceSelector, {
      label: "Fonte de reprodução",
      sources: [],
      selectedProviderId: null,
      onSelect: () => {},
      mirrorOptions: selectorOptions,
      selectedMirrorId: "vidfast",
      onSelectMirror: () => {},
      activeLabel: "vidfast",
    }),
  );
  assert.match(selectorHtml, /Todos \(Auto\)/);
  assert.match(selectorHtml, /data-mirror-id="vidlink"/);
  assert.match(selectorHtml, /data-mirror-id="vidfast"/);
  assert.match(selectorHtml, /Ativo: vidfast/);
  assert.match(selectorHtml, /aria-checked="true"[^>]*data-mirror-id="vidfast"/);

  const diagnosticsModule = await server.ssrLoadModule("/src/components/SourceDiagnosticsPanel.tsx");
  const SourceDiagnosticsPanel = diagnosticsModule.default;
  const diagnosticsHtml = renderToStaticMarkup(
    React.createElement(SourceDiagnosticsPanel, {
      activeLabel: "vidfast",
      activeMirrorId: "vidfast",
      diagnostics: [
        {
          plugin_id: "niche-movies-series-en",
          plugin_name: "Filmes & Séries EN",
          mirror_id: "vidlink",
          mirror_name: "vidlink",
          action: "streams",
          enabled: true,
          status: "skipped",
          elapsed_ms: 0,
          reason: "Não consultado: espelho 'vidfast' selecionado manualmente",
        },
        {
          plugin_id: "niche-movies-series-en",
          plugin_name: "Filmes & Séries EN",
          mirror_id: "vidfast",
          mirror_name: "vidfast",
          action: "streams",
          enabled: true,
          status: "ok",
          elapsed_ms: 120,
          reason: "Retornou 1 fonte(s)",
        },
      ],
    }),
  );
  assert.match(diagnosticsHtml, /Ativo: vidfast/);
  assert.match(diagnosticsHtml, />ativo</);
  assert.match(diagnosticsHtml, /Retornou 1 fonte\(s\)/);

  console.log("VIDEO_PLAYER_EMBED_MAGNET_TESTS_OK");
} finally {
  await server.close();
}
