package com.mythra.app

import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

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

    // Repassa status bar, navigation bar e display cutout como padding nativo
    // no container do WebView. Em WebViews Android onde env(safe-area-inset-*)
    // não é exposto, isso mantém logo/status/controles fora das barras do
    // sistema; o CSS complementa com --safe-* em WebViews/iOS que suportam env().
    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars =
        insets.getInsets(
          WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
        )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
    ViewCompat.requestApplyInsets(content)

    // A API/proxy local roda em http://127.0.0.1:{porta} e alguns espelhos de
    // embed redirecionam para subdomínios http://. Libera mixed content no
    // WebView Android (o WebView já está em http://tauri.localhost) e permite
    // autoplay de streams locais após interação do usuário.
    window.decorView.post { configureWebView() }
  }

  override fun onPostResume() {
    super.onPostResume()
    configureWebView()
  }

  private fun configureWebView() {
    val webView = findWebView(window.decorView) ?: return
    val settings = webView.settings
    settings.setMixedContentMode(WebSettings.MIXED_CONTENT_ALWAYS_ALLOW)
    settings.setDomStorageEnabled(true)
    settings.setMediaPlaybackRequiresUserGesture(false)
    settings.setJavaScriptCanOpenWindowsAutomatically(false)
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
