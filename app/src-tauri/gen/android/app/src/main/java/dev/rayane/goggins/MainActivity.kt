package dev.rayane.goggins

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.CallLog
import android.provider.Telephony
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

class MainActivity : TauriActivity() {
  private var bridgeWebView: WebView? = null
  private val asked = mutableSetOf<String>()

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    val content = findViewById<View>(android.R.id.content)
    content.setBackgroundColor(getColor(R.color.desk))
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
      val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
      view.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))
      WindowInsetsCompat.CONSUMED
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    bridgeWebView = webView
    webView.addJavascriptInterface(AndroidBridge(), "GogginsAndroid")
    dispatchIntent(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    dispatchIntent(intent)
  }

  private fun dispatchIntent(intent: Intent?) {
    if (intent == null) return
    val web = bridgeWebView ?: return
    if (intent.action == Intent.ACTION_ASSIST) {
      web.post { web.evaluateJavascript("window.dispatchEvent(new Event('goggins-voice-trigger'))", null) }
      return
    }
    val callId = intent.getStringExtra("goggins_call_id") ?: return
    val payload = JSONObject()
      .put("id", callId)
      .put("kind", "call")
      .put("title", intent.getStringExtra("goggins_call_title") ?: "Goggins")
      .put("body", intent.getStringExtra("goggins_call_body") ?: "Incoming call")
    val js = "document.dispatchEvent(new CustomEvent('goggins-notifications',{detail:[${payload}]}))"
    web.post { web.evaluateJavascript(js, null) }
  }

  /** Ask, once per launch, for the permissions this build declares and lacks; true when a prompt opens. */
  private fun ask(vararg wanted: String): Boolean {
    val declared = packageManager.getPackageInfo(packageName, PackageManager.GET_PERMISSIONS).requestedPermissions.orEmpty()
    val missing = wanted.filter {
      it in declared && it !in asked &&
        ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
    }
    if (missing.isEmpty()) return false
    asked += missing
    runOnUiThread { requestPermissions(missing.toTypedArray()) {} }
    return true
  }

  private inner class AndroidBridge {
    @JavascriptInterface
    fun askPhoneSources(): Boolean = ask(Manifest.permission.READ_SMS, Manifest.permission.READ_CALL_LOG)

    @JavascriptInterface
    fun openUrl(url: String) {
      val uri = Uri.parse(url)
      if (uri.scheme != "http" && uri.scheme != "https") return
      startActivity(Intent(Intent.ACTION_VIEW, uri))
    }

    @JavascriptInterface
    fun configureSync(serverUrl: String, token: String) {
      val prefs = getSharedPreferences(GogginsSyncService.PREFS_NAME, Context.MODE_PRIVATE)
      prefs.edit()
        .putString(GogginsSyncService.KEY_SERVER_URL, serverUrl)
        .putString(GogginsSyncService.KEY_TOKEN, token)
        .apply()
      val svc = Intent(this@MainActivity, GogginsSyncService::class.java)
      if (serverUrl.isNotBlank() && token.isNotBlank()) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) ask(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) startForegroundService(svc)
        else startService(svc)
      } else {
        stopService(svc)
      }
    }

    @JavascriptInterface
    fun drainNotifications(): String = GogginsNotificationListener.drainJson()

    @JavascriptInterface
    fun readSms(sinceMs: Long): String {
      if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.READ_SMS)
        != PackageManager.PERMISSION_GRANTED
      ) {
        return "[]"
      }
      val arr = JSONArray()
      val fmt = SimpleDateFormat("yyyy-MM-dd", Locale.US)
      contentResolver.query(
        Telephony.Sms.CONTENT_URI,
        arrayOf(Telephony.Sms._ID, Telephony.Sms.ADDRESS, Telephony.Sms.BODY, Telephony.Sms.DATE),
        "${Telephony.Sms.DATE} >= ?",
        arrayOf(sinceMs.toString()),
        "${Telephony.Sms.DATE} DESC",
      )?.use { c ->
        var n = 0
        while (c.moveToNext() && n < 100) {
          val id = c.getString(0) ?: continue
          val addr = c.getString(1).orEmpty()
          val body = c.getString(2).orEmpty()
          val ts = c.getLong(3)
          arr.put(
            JSONObject()
              .put("kind", "sms")
              .put("external_id", "sms-$id")
              .put("date", fmt.format(Date(ts)))
              .put("sender", addr)
              .put("subject", "SMS from $addr")
              .put("body", body)
          )
          n++
        }
      }
      return arr.toString()
    }

    @JavascriptInterface
    fun readCallLog(sinceMs: Long): String {
      if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.READ_CALL_LOG)
        != PackageManager.PERMISSION_GRANTED
      ) {
        return "[]"
      }
      val arr = JSONArray()
      val fmt = SimpleDateFormat("yyyy-MM-dd", Locale.US)
      contentResolver.query(
        CallLog.Calls.CONTENT_URI,
        arrayOf(CallLog.Calls._ID, CallLog.Calls.NUMBER, CallLog.Calls.DATE, CallLog.Calls.DURATION, CallLog.Calls.TYPE),
        "${CallLog.Calls.DATE} >= ?",
        arrayOf(sinceMs.toString()),
        "${CallLog.Calls.DATE} DESC",
      )?.use { c ->
        var n = 0
        while (c.moveToNext() && n < 100) {
          val id = c.getString(0) ?: continue
          val num = c.getString(1).orEmpty()
          val ts = c.getLong(2)
          val dur = c.getLong(3)
          val kind = c.getInt(4)
          arr.put(
            JSONObject()
              .put("kind", "call")
              .put("external_id", "call-$id")
              .put("date", fmt.format(Date(ts)))
              .put("sender", num)
              .put("subject", "Call $num")
              .put("body", "Type $kind, duration ${dur}s")
          )
          n++
        }
      }
      return arr.toString()
    }

    @JavascriptInterface
    fun startOfflineSpeech() {
      runOnUiThread {
        if (!SpeechRecognizer.isRecognitionAvailable(this@MainActivity)) return@runOnUiThread
        val sr = SpeechRecognizer.createSpeechRecognizer(this@MainActivity)
        sr.setRecognitionListener(object : RecognitionListener {
          override fun onReadyForSpeech(params: Bundle?) {}
          override fun onBeginningOfSpeech() {}
          override fun onRmsChanged(rmsdB: Float) {}
          override fun onBufferReceived(buffer: ByteArray?) {}
          override fun onEndOfSpeech() {}
          override fun onError(error: Int) { sr.destroy() }
          override fun onPartialResults(partialResults: Bundle?) {}
          override fun onEvent(eventType: Int, params: Bundle?) {}
          override fun onResults(results: Bundle?) {
            val text = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull().orEmpty()
            if (text.isNotBlank()) {
              val js = "document.dispatchEvent(new CustomEvent('voiceturn',{detail:{text:${JSONObject.quote(text)}}}))"
              bridgeWebView?.evaluateJavascript(js, null)
            }
            sr.destroy()
          }
        })
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
          putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
          putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, true)
        }
        sr.startListening(intent)
      }
    }
  }
}
