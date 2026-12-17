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

  console.log("VIDEO_PLAYER_EMBED_MAGNET_TESTS_OK");
} finally {
  await server.close();
}
