package expo.modules.rustbridge

import android.os.Bundle
import android.view.Gravity
import android.widget.TextView
import com.journeyapps.barcodescanner.CaptureActivity

/**
 * ZXing's scanner with its prompt kept above the navigation bar: Android 15+ draws every
 * app edge to edge, which put the text underneath it.
 */
class QrScannerActivity : CaptureActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val prompt = findViewById<TextView>(com.google.zxing.client.android.R.id.zxing_status_view) ?: return
    val space = (PROMPT_PADDING_DP * resources.displayMetrics.density).toInt()
    prompt.gravity = Gravity.CENTER
    prompt.setPadding(space, space, space, space)
    prompt.setOnApplyWindowInsetsListener { view, insets ->
      // Deprecated in API 30, but the replacement doesn't exist on the oldest we support.
      @Suppress("DEPRECATION")
      view.setPadding(space, space, space, space + insets.systemWindowInsetBottom)
      insets
    }
  }

  private companion object {
    const val PROMPT_PADDING_DP = 24
  }
}
