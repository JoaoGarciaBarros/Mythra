package com.mythra.app

import android.annotation.SuppressLint
import android.app.Activity
import android.app.PendingIntent
import android.app.PictureInPictureParams
import android.app.RemoteAction
import android.app.UiModeManager
import android.content.BroadcastReceiver
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.drawable.Icon
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Message
import android.provider.MediaStore
import android.util.Log
import android.util.Rational
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.ConsoleMessage
import android.webkit.GeolocationPermissions
import android.webkit.JavascriptInterface
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import java.io.ByteArrayInputStream
import java.io.File
import java.io.FileInputStream
import java.util.Locale
import kotlin.math.roundToInt
import org.json.JSONObject

private val BLOCKED_AD_HOST_SUFFIXES =
  listOf(
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "adservice.google.com",
    "adnxs.com",
    "criteo.com",
    "popads.net",
    "popcash.net",
    "propellerads.com",
    "onclickads.net",
    "adsterra.com",
    "hilltopads.net",
    "clickadu.com",
    "juicyads.com",
    "exoclick.com",
    "trafficjunky.com",
    "adcash.com",
    "mgid.com",
    "revcontent.com",
    "taboola.com",
    "outbrain.com",
    "popunder.net",
    "popunder.ru",
  )

private val BLOCKED_AD_HOST_FRAGMENTS =
  listOf(
    "adservice.google.",
    "popunder.",
  )

private val BLOCKED_URL_PATTERNS =
  listOf(
    "/popunder",
    "popunder.",
    "/popup-ad",
    "/ad-redirect",
    "ad_redirect",
    "adclick",
    "click-through-ad",
  )

private val ALLOWED_NAVIGATION_SCHEMES = setOf("http", "https", "data", "blob", "about", "tauri")

private const val ACTION_PIP_REWIND = "com.mythra.app.PIP_REWIND"
private const val ACTION_PIP_TOGGLE_PLAY = "com.mythra.app.PIP_TOGGLE_PLAY"
private const val ACTION_PIP_FORWARD = "com.mythra.app.PIP_FORWARD"
private const val EXPORT_DOCUMENT_REQUEST_CODE = 4102

private fun isBlockedAdHost(host: String): Boolean {
  val normalized = host.trim().trimEnd('.').lowercase(Locale.ROOT)
  if (normalized.isEmpty()) {
    return false
  }
  if (BLOCKED_AD_HOST_SUFFIXES.any { normalized == it || normalized.endsWith(".$it") }) {
    return true
  }
  return BLOCKED_AD_HOST_FRAGMENTS.any { normalized.contains(it) }
}

private fun isBlockedAdUrl(rawUrl: String): Boolean {
  val lower = rawUrl.lowercase(Locale.ROOT)
  val host =
    try {
      Uri.parse(rawUrl).host.orEmpty()
    } catch (_: Throwable) {
      ""
    }
  if (isBlockedAdHost(host)) {
    return true
  }
  return BLOCKED_URL_PATTERNS.any { lower.contains(it) }
}

private fun blockedAdResponse(): WebResourceResponse {
  val headers = hashMapOf("Cache-Control" to "no-store")
  return WebResourceResponse(
    "text/plain",
    "utf-8",
    204,
    "No Content",
    headers,
    ByteArrayInputStream(ByteArray(0)),
  )
}

class MainActivity : TauriActivity() {
  // O WryActivity adiciona o próprio callback de Voltar quando isto é true.
  // Desligamos para controlar fullscreen/anúncios/evento JS em um único lugar.
  override val handleBackNavigation: Boolean = false

  private var customView: View? = null
  private var customViewCallback: WebChromeClient.CustomViewCallback? = null
  private var customViewContainer: FrameLayout? = null
  private var appHost: String? = null
  private var pipBridgeWebView: WebView? = null
  private var downloadsBridgeWebView: WebView? = null
  private var nativeBridgeWebView: WebView? = null
  private var pendingExportSource: String? = null
  private var pendingExportName: String? = null
  private var pendingExportMime: String? = null
  @Volatile private var isVideoPlaying: Boolean = false
  @Volatile private var isVideoScreen: Boolean = false
  private var lastPipWidth: Int = 16
  private var lastPipHeight: Int = 9
  private var pipEntering: Boolean = false
  private var pipReceiverRegistered: Boolean = false
  private val pipActionReceiver = PipActionReceiver()

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    registerPipActionReceiver()
    if (isTvDevice()) {
      requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
    }

    // Edge-to-edge consistente em todas as versões suportadas (minSdk 24).
    WindowCompat.setDecorFitsSystemWindows(window, false)
    window.statusBarColor = Color.TRANSPARENT
    window.navigationBarColor = Color.TRANSPARENT
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      window.isStatusBarContrastEnforced = false
      window.isNavigationBarContrastEnforced = false
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
      window.attributes =
        window.attributes.apply {
          layoutInDisplayCutoutMode =
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
    }

    // Tema escuro do Mythra: ícones claros nas barras do sistema.
    val insetsController = WindowCompat.getInsetsController(window, window.decorView)
    insetsController.isAppearanceLightStatusBars = false
    insetsController.isAppearanceLightNavigationBars = false

    // Repassa status bar, navigation bar, display cutout e IME como padding
    // nativo no container do WebView.
    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars =
        insets.getInsets(
          WindowInsetsCompat.Type.systemBars() or
            WindowInsetsCompat.Type.displayCutout() or
            WindowInsetsCompat.Type.ime()
        )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
    ViewCompat.requestApplyInsets(content)

    // Voltar: primeiro sai do fullscreen nativo do WebView; depois navega o
    // histórico (inclusive redirects); por fim entrega o evento para a UI
    // fechar overlays/embeds. Se a UI não tratar, encerra a activity.
    onBackPressedDispatcher.addCallback(
      this,
      object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
          if (customView != null) {
            hideCustomView()
            return
          }
          val webView = findWebView(window.decorView)
          if (webView == null) {
            performDefaultBack(this)
            return
          }
          if (webView.canGoBack()) {
            webView.goBack()
            return
          }
          val callback = this
          webView.evaluateJavascript(
            "(function(){try{var e=new Event('mythra:android-back',{cancelable:true});" +
              "return window.dispatchEvent(e)?'0':'1';}catch(_){return '0';}})()",
          ) { result ->
            if (isFinishing || isDestroyed) {
              return@evaluateJavascript
            }
            // '1' = a UI chamou preventDefault() e tratou o Voltar.
            if (result != "1" && result != "\"1\"") {
              performDefaultBack(callback)
            }
          }
        }
      },
    )

    // O backend local em http://127.0.0.1:{porta} é liberado pelo network
    // security config; conteúdo remoto misto usa modo de compatibilidade em
    // vez de permitir mixed content irrestrito.
    window.decorView.post { configureWebView() }
  }

  override fun onPostResume() {
    super.onPostResume()
    configureWebView()
  }

  override fun onWebViewCreate(webView: WebView) {
    // Neste ponto o Wry ainda vai instalar os clients dele; aplicamos as
    // settings imediatamente e envolvemos os clients logo após o retorno.
    configureWebView(webView, wrapClients = false)
    webView.post { configureWebView(webView, wrapClients = true) }
  }

  override fun onWebViewHistoryChanged(webView: WebView) {
    // Garante que os clients continuem envolvidos após qualquer recriação.
    configureWebView(webView, wrapClients = true)
  }

  override fun onPause() {
    super.onPause()
    val inPip =
      Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
        (isInPictureInPictureMode || pipEntering)
    if (inPip) {
      // A WryActivity.onPause() já chamou mWebView.onPause(); em PiP mantemos
      // o WebView ativo para o vídeo continuar tocando na janela flutuante.
      findWebView(window.decorView)?.let { webView ->
        webView.resumeTimers()
        webView.onResume()
      }
    }
  }

  override fun onDestroy() {
    isVideoPlaying = false
    isVideoScreen = false
    pipEntering = false
    pipBridgeWebView = null
    downloadsBridgeWebView = null
    nativeBridgeWebView = null
    pendingExportSource = null
    pendingExportName = null
    pendingExportMime = null
    unregisterPipActionReceiver()
    if (customViewContainer != null) {
      hideCustomView()
    }
    super.onDestroy()
  }

  @Deprecated("Deprecated in Java")
  override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
    super.onActivityResult(requestCode, resultCode, data)
    if (requestCode != EXPORT_DOCUMENT_REQUEST_CODE) {
      return
    }
    val sourcePath = pendingExportSource
    val displayName = pendingExportName ?: "video"
    pendingExportSource = null
    pendingExportName = null
    pendingExportMime = null
    val destination = data?.data
    if (resultCode != Activity.RESULT_OK || destination == null || sourcePath == null) {
      if (resultCode != Activity.RESULT_OK) {
        dispatchExportResult(false, null, "Exportação cancelada.")
      }
      return
    }
    Thread {
      try {
        val source = File(sourcePath)
        if (!isAllowedExportSource(source)) {
          throw IllegalStateException("Arquivo inválido para exportação.")
        }
        val output =
          contentResolver.openOutputStream(destination)
            ?: throw IllegalStateException("Destino de exportação inválido.")
        output.use { stream ->
          FileInputStream(source).use { input -> input.copyTo(stream) }
        }
        dispatchExportResult(true, "Downloads/$displayName", null)
      } catch (error: Throwable) {
        Log.e("MythraDownloads", "Falha ao exportar via ACTION_CREATE_DOCUMENT", error)
        dispatchExportResult(false, null, error.message ?: "Falha ao exportar arquivo.")
      }
    }.start()
  }

  override fun onUserLeaveHint() {
    super.onUserLeaveHint()
    if (
      !isVideoPlaying ||
      !isOnVideoScreen() ||
      !supportsPictureInPicture() ||
      isFinishing ||
      isDestroyed
    ) {
      return
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && isInPictureInPictureMode) {
      return
    }
    try {
      enterPictureInPictureSafely(lastPipWidth, lastPipHeight)
    } catch (error: Throwable) {
      Log.e("MythraPiP", "Falha inesperada no PiP automático", error)
    }
  }

  private fun isOnVideoScreen(): Boolean {
    if (isVideoScreen) {
      return true
    }
    val webView = findWebView(window.decorView) ?: return false
    val url = webView.url.orEmpty().lowercase(Locale.ROOT)
    return url.contains("#/watch/") || url.contains("/watch/")
  }

  @Suppress("UnspecifiedRegisterReceiverFlag")
  private fun registerPipActionReceiver() {
    if (pipReceiverRegistered) {
      return
    }
    val filter =
      IntentFilter().apply {
        addAction(ACTION_PIP_REWIND)
        addAction(ACTION_PIP_TOGGLE_PLAY)
        addAction(ACTION_PIP_FORWARD)
      }
    try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        registerReceiver(pipActionReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
      } else {
        registerReceiver(pipActionReceiver, filter)
      }
      pipReceiverRegistered = true
    } catch (error: Throwable) {
      Log.w("MythraPiP", "Falha ao registrar receiver de ações do PiP", error)
    }
  }

  private fun unregisterPipActionReceiver() {
    if (!pipReceiverRegistered) {
      return
    }
    try {
      unregisterReceiver(pipActionReceiver)
    } catch (error: IllegalArgumentException) {
      Log.w("MythraPiP", "Receiver de ações do PiP já não estava registrado", error)
    } finally {
      pipReceiverRegistered = false
    }
  }

  @SuppressLint("NewApi")
  override fun onPictureInPictureModeChanged(
    isInPictureInPictureMode: Boolean,
    newConfig: Configuration,
  ) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
    }
    if (!isInPictureInPictureMode) {
      pipEntering = false
    }
    dispatchPipChange(isInPictureInPictureMode)
  }

  private fun supportsPictureInPicture(): Boolean =
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
      packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)

  private fun isTvDevice(): Boolean {
    return try {
      val uiModeManager =
        getSystemService(Context.UI_MODE_SERVICE) as? UiModeManager ?: return false
      uiModeManager.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION
    } catch (error: Throwable) {
      Log.e("MythraTv", "Falha ao detectar Android TV", error)
      false
    }
  }

  private inner class MythraNative {
    @JavascriptInterface
    fun isTv(): Boolean = isTvDevice()
  }

  private fun safePipAspectRatio(width: Int, height: Int): Rational {
    if (width <= 0 || height <= 0) {
      return Rational(16, 9)
    }
    val ratio = width.toFloat() / height.toFloat()
    if (!ratio.isFinite()) {
      return Rational(16, 9)
    }
    val clamped = ratio.coerceIn(0.42f, 2.38f)
    if (clamped == ratio) {
      return Rational(width, height)
    }
    return Rational((clamped * 1000f).roundToInt().coerceAtLeast(1), 1000)
  }

  @SuppressLint("NewApi")
  private fun buildPiPParams(
    width: Int,
    height: Int,
    playing: Boolean,
  ): PictureInPictureParams {
    val aspectRatio = safePipAspectRatio(width, height)
    val rewindAction =
      buildPipRemoteAction(
        action = ACTION_PIP_REWIND,
        iconRes = android.R.drawable.ic_media_rew,
        title = "Voltar 10 segundos",
        requestCode = 1,
      )
    val toggleAction =
      buildPipRemoteAction(
        action = ACTION_PIP_TOGGLE_PLAY,
        iconRes =
          if (playing) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play,
        title = if (playing) "Pausar" else "Reproduzir",
        requestCode = 2,
      )
    val forwardAction =
      buildPipRemoteAction(
        action = ACTION_PIP_FORWARD,
        iconRes = android.R.drawable.ic_media_ff,
        title = "Avançar 10 segundos",
        requestCode = 3,
      )
    return PictureInPictureParams.Builder()
      .setAspectRatio(aspectRatio)
      .setActions(listOf(rewindAction, toggleAction, forwardAction))
      .build()
  }

  @SuppressLint("NewApi")
  private fun buildPipRemoteAction(
    action: String,
    iconRes: Int,
    title: String,
    requestCode: Int,
  ): RemoteAction {
    val intent = Intent(action).setPackage(packageName)
    val pendingIntentFlags =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
      } else {
        PendingIntent.FLAG_UPDATE_CURRENT
      }
    val pendingIntent =
      PendingIntent.getBroadcast(
        this,
        requestCode,
        intent,
        pendingIntentFlags,
      )
    val icon = Icon.createWithResource(this, iconRes)
    return RemoteAction(icon, title, title, pendingIntent)
  }

  @SuppressLint("NewApi")
  private fun updatePictureInPictureParams(playing: Boolean) {
    if (!supportsPictureInPicture() || isFinishing || isDestroyed) {
      return
    }
    try {
      setPictureInPictureParams(buildPiPParams(lastPipWidth, lastPipHeight, playing))
    } catch (error: Throwable) {
      Log.e("MythraPiP", "Falha ao atualizar ações do PiP", error)
    }
  }

  @SuppressLint("NewApi")
  private fun enterPictureInPictureSafely(width: Int, height: Int) {
    if (!supportsPictureInPicture() || isFinishing || isDestroyed) {
      return
    }
    if (isInPictureInPictureMode) {
      return
    }
    val safeWidth = if (width > 0) width else lastPipWidth
    val safeHeight = if (height > 0) height else lastPipHeight
    lastPipWidth = safeWidth
    lastPipHeight = safeHeight
    pipEntering = true
    try {
      val params = buildPiPParams(safeWidth, safeHeight, isVideoPlaying)
      val entered = enterPictureInPictureMode(params)
      if (!entered) {
        pipEntering = false
      }
    } catch (error: Throwable) {
      pipEntering = false
      Log.e("MythraPiP", "Falha ao entrar em Picture-in-Picture", error)
    }
  }

  private fun dispatchPipChange(active: Boolean) {
    val webView = findWebView(window.decorView) ?: return
    val activeJs = if (active) "true" else "false"
    runOnUiThread {
      try {
        webView.evaluateJavascript(
          "window.dispatchEvent(new CustomEvent('mythra:pip-change',{detail:{active:$activeJs}}));",
          null,
        )
      } catch (error: Throwable) {
        Log.e("MythraPiP", "Falha ao notificar mudança de PiP no WebView", error)
      }
    }
  }

  private inner class PipActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context?, intent: Intent?) {
      val action = intent?.action ?: return
      val jsAction =
        when (action) {
          ACTION_PIP_REWIND -> "rewind"
          ACTION_PIP_TOGGLE_PLAY -> "toggle"
          ACTION_PIP_FORWARD -> "forward"
          else -> return
        }
      val webView = findWebView(window.decorView) ?: return
      runOnUiThread {
        if (jsAction == "toggle") {
          isVideoPlaying = !isVideoPlaying
          updatePictureInPictureParams(isVideoPlaying)
        }
        val script =
          "window.dispatchEvent(new CustomEvent('mythra:pip-action',{detail:{action:'$jsAction'}}));"
        try {
          webView.evaluateJavascript(script, null)
        } catch (error: Throwable) {
          Log.e("MythraPiP", "Falha ao enviar ação do PiP para o WebView", error)
        }
      }
    }
  }

  private fun installPipAlias(view: WebView) {
    if (!supportsPictureInPicture()) {
      return
    }
    view.evaluateJavascript(
      "try{window.__MYTHRA_ANDROID_PIP__ = window.__MYTHRA_ANDROID_PIP__ || window.MythraAndroidPiP;}catch(e){}",
      null,
    )
  }

  private inner class MythraAndroidPiP {
    @JavascriptInterface
    fun enterPiP(width: Int, height: Int) {
      runOnUiThread {
        try {
          enterPictureInPictureSafely(width, height)
        } catch (error: Throwable) {
          Log.e("MythraPiP", "Falha inesperada ao entrar em PiP", error)
        }
      }
    }

    @JavascriptInterface
    fun setVideoPlaying(playing: Boolean) {
      isVideoPlaying = playing
      runOnUiThread {
        try {
          updatePictureInPictureParams(playing)
        } catch (error: Throwable) {
          Log.e("MythraPiP", "Falha inesperada ao atualizar estado de vídeo no PiP", error)
        }
      }
    }

    @JavascriptInterface
    fun setVideoScreen(active: Boolean) {
      runOnUiThread {
        isVideoScreen = active
      }
    }
  }

  private inner class MythraAndroidDownloads {
    @JavascriptInterface
    fun exportToDownloads(filePath: String, displayName: String, mimeType: String) {
      runOnUiThread {
        try {
          startExportToDownloads(filePath, displayName, mimeType)
        } catch (error: Throwable) {
          Log.e("MythraDownloads", "Falha ao iniciar exportação para Downloads", error)
          dispatchExportResult(false, null, error.message ?: "Falha ao exportar arquivo.")
        }
      }
    }
  }

  private fun isAllowedExportSource(source: File): Boolean {
    if (!source.exists() || !source.isFile) {
      return false
    }
    val canonical = try {
      source.canonicalFile
    } catch (_: Throwable) {
      return false
    }
    val roots =
      listOfNotNull(
        dataDir,
        filesDir,
        cacheDir,
        getExternalFilesDir(null),
        getExternalCacheDir(),
      ).mapNotNull { root ->
        try {
          root.canonicalFile
        } catch (_: Throwable) {
          null
        }
      }
    return roots.any { root ->
      canonical == root || canonical.path.startsWith(root.path + File.separator)
    }
  }

  private fun sanitizeExportName(rawName: String): String {
    val cleaned =
      rawName.trim()
        .replace(Regex("[\\\\/:*?\"<>|\\u0000-\\u001F]"), "_")
        .trim('.', ' ')
    val base = if (cleaned.isBlank()) "video" else cleaned.take(140)
    return if (base.isBlank()) "video" else base
  }

  private fun resolveExportMime(mimeType: String, name: String): String {
    val provided = mimeType.trim()
    if (provided.isNotEmpty()) {
      return provided
    }
    return when (name.substringAfterLast('.', "").lowercase(Locale.ROOT)) {
      "mp4", "m4v" -> "video/mp4"
      "ts" -> "video/mp2t"
      "mkv" -> "video/x-matroska"
      "webm" -> "video/webm"
      else -> "application/octet-stream"
    }
  }

  @Suppress("DEPRECATION")
  private fun startExportToDownloads(filePath: String, displayName: String, mimeType: String) {
    val trimmedPath = filePath.trim()
    val source = File(trimmedPath)
    if (trimmedPath.isEmpty() || !isAllowedExportSource(source)) {
      dispatchExportResult(false, null, "Arquivo não encontrado ou fora da pasta permitida do app.")
      return
    }
    val name = sanitizeExportName(displayName.ifBlank { source.name })
    val mime = resolveExportMime(mimeType, name)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      Thread {
        try {
          val publicPath = copyToMediaStoreDownloads(source, name, mime)
          dispatchExportResult(true, publicPath, null)
        } catch (error: Throwable) {
          Log.e("MythraDownloads", "Falha ao salvar em Downloads via MediaStore", error)
          dispatchExportResult(false, null, error.message ?: "Falha ao salvar em Downloads.")
        }
      }.start()
      return
    }
    pendingExportSource = source.absolutePath
    pendingExportName = name
    pendingExportMime = mime
    val intent =
      Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
        addCategory(Intent.CATEGORY_OPENABLE)
        type = mime
        putExtra(Intent.EXTRA_TITLE, name)
      }
    try {
      startActivityForResult(intent, EXPORT_DOCUMENT_REQUEST_CODE)
    } catch (error: Throwable) {
      pendingExportSource = null
      pendingExportName = null
      pendingExportMime = null
      Log.e("MythraDownloads", "Falha ao abrir ACTION_CREATE_DOCUMENT", error)
      dispatchExportResult(false, null, error.message ?: "Falha ao abrir seletor de destino.")
    }
  }

  @SuppressLint("NewApi")
  private fun copyToMediaStoreDownloads(source: File, name: String, mime: String): String {
    val resolver = contentResolver
    val values =
      ContentValues().apply {
        put(MediaStore.MediaColumns.DISPLAY_NAME, name)
        put(MediaStore.MediaColumns.MIME_TYPE, mime)
        put(
          MediaStore.MediaColumns.RELATIVE_PATH,
          Environment.DIRECTORY_DOWNLOADS + "/Mythra",
        )
        put(MediaStore.MediaColumns.IS_PENDING, 1)
      }
    val collection = MediaStore.Downloads.EXTERNAL_CONTENT_URI
    val uri =
      resolver.insert(collection, values)
        ?: throw IllegalStateException("Não foi possível criar o arquivo em Downloads.")
    try {
      val output =
        resolver.openOutputStream(uri)
          ?: throw IllegalStateException("Não foi possível abrir o arquivo em Downloads.")
      output.use { stream ->
        FileInputStream(source).use { input -> input.copyTo(stream) }
      }
      val done = ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }
      resolver.update(uri, done, null, null)
    } catch (error: Throwable) {
      try {
        resolver.delete(uri, null, null)
      } catch (_: Throwable) {}
      throw error
    }
    return "Downloads/Mythra/$name"
  }

  private fun dispatchExportResult(success: Boolean, path: String?, error: String?) {
    val webView = findWebView(window.decorView) ?: return
    val pathJson = if (path == null) "null" else JSONObject.quote(path)
    val errorJson = if (error == null) "null" else JSONObject.quote(error)
    val script =
      "window.dispatchEvent(new CustomEvent('mythra:export-result',{detail:{success:$success,path:$pathJson,error:$errorJson}}));"
    runOnUiThread {
      try {
        webView.evaluateJavascript(script, null)
      } catch (failure: Throwable) {
        Log.e("MythraDownloads", "Falha ao notificar exportação no WebView", failure)
      }
    }
  }

  private fun configureWebView() {
    configureWebView(findWebView(window.decorView), wrapClients = true)
  }

  private fun configureWebView(webView: WebView?, wrapClients: Boolean) {
    val target = webView ?: return
    if (supportsPictureInPicture() && pipBridgeWebView !== target) {
      target.addJavascriptInterface(MythraAndroidPiP(), "MythraAndroidPiP")
      pipBridgeWebView = target
    }
    if (downloadsBridgeWebView !== target) {
      target.addJavascriptInterface(MythraAndroidDownloads(), "MythraAndroidDownloads")
      downloadsBridgeWebView = target
    }
    if (nativeBridgeWebView !== target) {
      target.addJavascriptInterface(MythraNative(), "MythraNative")
      nativeBridgeWebView = target
    }
    val settings = target.settings
    settings.setMixedContentMode(WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE)
    settings.setDomStorageEnabled(true)
    settings.setMediaPlaybackRequiresUserGesture(false)
    settings.setJavaScriptCanOpenWindowsAutomatically(false)
    // onCreateWindow retorna false: bloqueia pop-ups de anúncios e target=_blank.
    settings.setSupportMultipleWindows(true)
    settings.setSupportZoom(false)
    settings.builtInZoomControls = false
    settings.displayZoomControls = false
    settings.setGeolocationEnabled(true)
    val isTv = isTvDevice()
    target.isVerticalScrollBarEnabled = !isTv
    target.isHorizontalScrollBarEnabled = !isTv
    target.overScrollMode =
      if (isTv) View.OVER_SCROLL_NEVER else View.OVER_SCROLL_IF_CONTENT_SCROLLS

    if (wrapClients) {
      installClients(target)
    }
  }

  private fun installClients(webView: WebView) {
    val existingClient = existingWebViewClient(webView)
    if (existingClient != null && existingClient !is MythraWebViewClient) {
      webView.webViewClient = MythraWebViewClient(existingClient)
    }
    val existingChrome = existingWebChromeClient(webView)
    if (existingChrome !is MythraWebChromeClient) {
      webView.webChromeClient = MythraWebChromeClient(existingChrome)
    }
  }

  @SuppressLint("NewApi")
  private fun existingWebViewClient(webView: WebView): WebViewClient? {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      return try {
        webView.webViewClient
      } catch (_: Throwable) {
        null
      }
    }
    return try {
      val field = WebView::class.java.getDeclaredField("mWebViewClient")
      field.isAccessible = true
      field.get(webView) as? WebViewClient
    } catch (_: Throwable) {
      null
    }
  }

  @SuppressLint("NewApi")
  private fun existingWebChromeClient(webView: WebView): WebChromeClient? {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      return try {
        webView.webChromeClient
      } catch (_: Throwable) {
        null
      }
    }
    return try {
      val field = WebView::class.java.getDeclaredField("mWebChromeClient")
      field.isAccessible = true
      field.get(webView) as? WebChromeClient
    } catch (_: Throwable) {
      null
    }
  }

  @Suppress("DEPRECATION")
  private fun performDefaultBack(callback: OnBackPressedCallback) {
    callback.isEnabled = false
    try {
      onBackPressed()
    } finally {
      callback.isEnabled = true
    }
  }

  private fun showCustomView(view: View, callback: WebChromeClient.CustomViewCallback) {
    if (customViewContainer != null) {
      hideCustomView()
    }
    val decor = window.decorView as? ViewGroup ?: run {
      callback.onCustomViewHidden()
      return
    }
    (view.parent as? ViewGroup)?.removeView(view)
    val container =
      FrameLayout(this).apply {
        setBackgroundColor(Color.BLACK)
        layoutParams =
          ViewGroup.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
          )
      }
    container.addView(
      view,
      FrameLayout.LayoutParams(
        FrameLayout.LayoutParams.MATCH_PARENT,
        FrameLayout.LayoutParams.MATCH_PARENT,
      ),
    )
    decor.addView(container)
    customView = view
    customViewContainer = container
    customViewCallback = callback
    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    val controller = WindowCompat.getInsetsController(window, decor)
    controller.systemBarsBehavior =
      WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    controller.hide(
      WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
    )
  }

  private fun hideCustomView() {
    val container = customViewContainer ?: return
    (container.parent as? ViewGroup)?.removeView(container)
    customViewContainer = null
    customView = null
    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    controller.show(
      WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
    )
    val callback = customViewCallback
    customViewCallback = null
    callback?.onCustomViewHidden()
    ViewCompat.requestApplyInsets(findViewById(android.R.id.content))
  }

  private fun isBlockedNavigation(rawUrl: String, isMainFrame: Boolean): Boolean {
    if (rawUrl.isBlank() || rawUrl.startsWith("about:", ignoreCase = true)) {
      return false
    }
    val uri =
      try {
        Uri.parse(rawUrl)
      } catch (_: Throwable) {
        return true
      }
    val scheme = uri.scheme?.lowercase(Locale.ROOT).orEmpty()
    if (scheme.isNotEmpty() && scheme !in ALLOWED_NAVIGATION_SCHEMES) {
      return true
    }
    if (isBlockedAdUrl(rawUrl)) {
      return true
    }
    // Impede que iframes/embeds (mesmo sem sandbox) ou redirects de anúncio
    // troquem a página principal do app por um domínio externo.
    if (isMainFrame && scheme in setOf("http", "https")) {
      val expected = appHost
      val target = uri.host?.lowercase(Locale.ROOT)
      if (expected != null && target != null && target != expected) {
        return true
      }
    }
    return false
  }

  private inner class MythraWebViewClient(private val delegate: WebViewClient?) :
    WebViewClient() {
    override fun shouldInterceptRequest(
      view: WebView,
      request: WebResourceRequest,
    ): WebResourceResponse? {
      if (isBlockedAdUrl(request.url.toString())) {
        return blockedAdResponse()
      }
      return delegate?.shouldInterceptRequest(view, request)
        ?: super.shouldInterceptRequest(view, request)
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
      if (isBlockedNavigation(request.url.toString(), request.isForMainFrame)) {
        return true
      }
      return delegate?.shouldOverrideUrlLoading(view, request)
        ?: super.shouldOverrideUrlLoading(view, request)
    }

    @Suppress("DEPRECATION")
    @Deprecated("Deprecated in Java")
    override fun shouldOverrideUrlLoading(view: WebView, url: String): Boolean {
      if (isBlockedNavigation(url, true)) {
        return true
      }
      return delegate?.shouldOverrideUrlLoading(view, url)
        ?: super.shouldOverrideUrlLoading(view, url)
    }

    override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
      if (appHost == null) {
        val uri = try {
          Uri.parse(url)
        } catch (_: Throwable) {
          null
        }
        val scheme = uri?.scheme?.lowercase(Locale.ROOT).orEmpty()
        if (scheme == "http" || scheme == "https") {
          appHost = uri?.host?.lowercase(Locale.ROOT)
        }
      }
      delegate?.onPageStarted(view, url, favicon) ?: super.onPageStarted(view, url, favicon)
    }

    override fun onPageFinished(view: WebView, url: String) {
      delegate?.onPageFinished(view, url) ?: super.onPageFinished(view, url)
      installPipAlias(view)
    }

    override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
      delegate?.doUpdateVisitedHistory(view, url, isReload)
        ?: super.doUpdateVisitedHistory(view, url, isReload)
    }

    override fun onReceivedError(
      view: WebView,
      request: WebResourceRequest,
      error: WebResourceError,
    ) {
      delegate?.onReceivedError(view, request, error) ?: super.onReceivedError(view, request, error)
    }

    override fun onReceivedHttpError(
      view: WebView,
      request: WebResourceRequest,
      errorResponse: WebResourceResponse,
    ) {
      delegate?.onReceivedHttpError(view, request, errorResponse)
        ?: super.onReceivedHttpError(view, request, errorResponse)
    }

    override fun onLoadResource(view: WebView, url: String) {
      delegate?.onLoadResource(view, url) ?: super.onLoadResource(view, url)
    }
  }

  private inner class MythraWebChromeClient(private val delegate: WebChromeClient?) :
    WebChromeClient() {
    override fun onShowCustomView(view: View, callback: WebChromeClient.CustomViewCallback) {
      showCustomView(view, callback)
    }

    override fun onHideCustomView() {
      hideCustomView()
    }

    override fun onCreateWindow(
      view: WebView?,
      isDialog: Boolean,
      isUserGesture: Boolean,
      resultMsg: Message?,
    ): Boolean = false

    override fun onProgressChanged(view: WebView?, newProgress: Int) {
      if (delegate != null) {
        delegate.onProgressChanged(view, newProgress)
      } else {
        super.onProgressChanged(view, newProgress)
      }
    }

    override fun onConsoleMessage(consoleMessage: ConsoleMessage): Boolean {
      return delegate?.onConsoleMessage(consoleMessage)
        ?: super.onConsoleMessage(consoleMessage)
    }

    override fun onPermissionRequest(request: PermissionRequest) {
      if (delegate != null) {
        delegate.onPermissionRequest(request)
      } else {
        super.onPermissionRequest(request)
      }
    }

    override fun onGeolocationPermissionsShowPrompt(
      origin: String,
      callback: GeolocationPermissions.Callback,
    ) {
      if (delegate != null) {
        delegate.onGeolocationPermissionsShowPrompt(origin, callback)
      } else {
        super.onGeolocationPermissionsShowPrompt(origin, callback)
      }
    }

    override fun onShowFileChooser(
      webView: WebView,
      filePathCallback: ValueCallback<Array<Uri?>?>,
      fileChooserParams: WebChromeClient.FileChooserParams,
    ): Boolean {
      return delegate?.onShowFileChooser(webView, filePathCallback, fileChooserParams)
        ?: super.onShowFileChooser(webView, filePathCallback, fileChooserParams)
    }

    override fun onJsAlert(
      view: WebView,
      url: String,
      message: String,
      result: JsResult,
    ): Boolean {
      return delegate?.onJsAlert(view, url, message, result)
        ?: super.onJsAlert(view, url, message, result)
    }

    override fun onJsConfirm(
      view: WebView,
      url: String,
      message: String,
      result: JsResult,
    ): Boolean {
      return delegate?.onJsConfirm(view, url, message, result)
        ?: super.onJsConfirm(view, url, message, result)
    }

    override fun onJsPrompt(
      view: WebView,
      url: String,
      message: String,
      defaultValue: String,
      result: JsPromptResult,
    ): Boolean {
      return delegate?.onJsPrompt(view, url, message, defaultValue, result)
        ?: super.onJsPrompt(view, url, message, defaultValue, result)
    }

    override fun getDefaultVideoPoster(): Bitmap? {
      return delegate?.defaultVideoPoster ?: super.getDefaultVideoPoster()
    }

    override fun onReceivedTitle(view: WebView, title: String) {
      if (delegate != null) {
        delegate.onReceivedTitle(view, title)
      } else {
        super.onReceivedTitle(view, title)
      }
    }

    override fun onCloseWindow(window: WebView) {
      if (delegate != null) {
        delegate.onCloseWindow(window)
      } else {
        super.onCloseWindow(window)
      }
    }
  }

  private fun findWebView(view: View): WebView? {
    if (view is WebView) {
      return view
    }
    if (view is ViewGroup) {
      for (index in 0 until view.childCount) {
        val found = findWebView(view.getChildAt(index))
        if (found != null) {
          return found
        }
      }
    }
    return null
  }
}
