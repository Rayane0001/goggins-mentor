package dev.rayane.goggins

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import org.json.JSONArray
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.atomic.AtomicBoolean

/** Foreground service polling Goggins notifications and calls over Tailscale (no FCM). */
class GogginsSyncService : Service() {
  private val running = AtomicBoolean(false)
  private var worker: Thread? = null
  private val seen = LinkedHashSet<String>()

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    createChannels()
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val (serverUrl, token) = pairing()
    if (serverUrl.isEmpty() || token.isEmpty()) {
      stopSelf()
      return START_NOT_STICKY
    }

    startForeground(FG_ID, buildForegroundNotification())
    if (running.compareAndSet(false, true)) {
      worker = Thread { pollLoop() }.apply {
        isDaemon = true
        start()
      }
    }
    return START_STICKY
  }

  override fun onDestroy() {
    running.set(false)
    worker?.interrupt()
    worker = null
    super.onDestroy()
  }

  private fun pairing(): Pair<String, String> {
    val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    return prefs.getString(KEY_SERVER_URL, "")?.trim().orEmpty().trimEnd('/') to
      prefs.getString(KEY_TOKEN, "")?.trim().orEmpty()
  }

  private fun pollLoop() {
    while (running.get()) {
      try {
        // Read again each time: the phone may have been paired anew since the service started.
        val (serverUrl, token) = pairing()
        val url = URL("$serverUrl/notifications?since=0&wait=25")
        val conn = (url.openConnection() as HttpURLConnection).apply {
          requestMethod = "GET"
          connectTimeout = 10_000
          readTimeout = 32_000
          setRequestProperty("Authorization", "Bearer $token")
        }
        try {
          if (conn.responseCode in 200..299) {
            val body = conn.inputStream.bufferedReader().use { it.readText() }
            val arr = JSONArray(body)
            for (i in 0 until arr.length()) {
              val item = arr.getJSONObject(i)
              val id = item.optString("id")
              if (id.isEmpty() || !seen.add(id)) continue
              while (seen.size > 200) seen.remove(seen.first())
              postNotification(
                id = id,
                kind = item.optString("kind", "alert"),
                title = item.optString("title", "goggins"),
                body = item.optString("body", ""),
              )
            }
          } else {
            Thread.sleep(5_000)
          }
        } finally {
          conn.disconnect()
        }
      } catch (_: InterruptedException) {
        break
      } catch (_: Exception) {
        try {
          Thread.sleep(5_000)
        } catch (_: InterruptedException) {
          break
        }
      }
    }
  }

  private fun createChannels() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val nm = getSystemService(NotificationManager::class.java) ?: return
    nm.createNotificationChannel(
      NotificationChannel(CH_SYNC, "Background sync", NotificationManager.IMPORTANCE_LOW)
    )
    nm.createNotificationChannel(
      NotificationChannel(CH_ALERTS, "Alerts", NotificationManager.IMPORTANCE_DEFAULT)
    )
    nm.createNotificationChannel(
      NotificationChannel(CH_CALLS, "Incoming calls", NotificationManager.IMPORTANCE_HIGH)
    )
  }

  private fun buildForegroundNotification(): Notification {
    val open = PendingIntent.getActivity(
      this,
      0,
      Intent(this, MainActivity::class.java),
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
    return NotificationCompat.Builder(this, CH_SYNC)
      .setSmallIcon(R.drawable.ic_stat_goggins)
      .setContentTitle("Goggins connected")
      .setContentText("Listening over Tailscale")
      .setOngoing(true)
      .setContentIntent(open)
      .build()
  }

  private fun postNotification(id: String, kind: String, title: String, body: String) {
    val nm = getSystemService(NotificationManager::class.java) ?: return
    val intent = Intent(this, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
      if (kind == "call") {
        putExtra("goggins_call_id", id)
        putExtra("goggins_call_title", title)
        putExtra("goggins_call_body", body)
      }
    }
    val pi = PendingIntent.getActivity(
      this,
      id.hashCode(),
      intent,
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
    val channel = if (kind == "call") CH_CALLS else CH_ALERTS
    val builder = NotificationCompat.Builder(this, channel)
      .setSmallIcon(R.drawable.ic_stat_goggins)
      .setContentTitle(title)
      .setContentText(body)
      .setAutoCancel(true)
      .setContentIntent(pi)
    if (kind == "call") {
      builder.setCategory(NotificationCompat.CATEGORY_CALL)
        .setPriority(NotificationCompat.PRIORITY_HIGH)
        .setFullScreenIntent(pi, true)
    }
    nm.notify(id.hashCode(), builder.build())
  }

  companion object {
    const val PREFS_NAME = "goggins_sync"
    const val KEY_SERVER_URL = "server_url"
    const val KEY_TOKEN = "token"
    private const val FG_ID = 7717
    private const val CH_SYNC = "goggins_sync"
    private const val CH_ALERTS = "goggins_alerts"
    private const val CH_CALLS = "goggins_calls"
  }
}
