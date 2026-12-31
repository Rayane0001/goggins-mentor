package dev.rayane.goggins

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import org.json.JSONArray
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** Captures incoming notifications (including Discord) into an in-memory ring queue for phone sync. */
class GogginsNotificationListener : NotificationListenerService() {
  override fun onNotificationPosted(sbn: StatusBarNotification?) {
    if (sbn == null) return
    val pkg = sbn.packageName ?: return
    if (pkg == packageName) return
    val extras = sbn.notification?.extras ?: return
    val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
    val text = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString().orEmpty()
    if (title.isEmpty() && text.isEmpty()) return

    val kind = if (pkg == "com.discord") "discord" else "notification"
    val date = SimpleDateFormat("yyyy-MM-dd", Locale.US).format(Date(sbn.postTime))
    val obj = JSONObject()
      .put("kind", kind)
      .put("external_id", "${pkg}:${sbn.id}:${sbn.postTime}")
      .put("date", date)
      .put("sender", if (title.isEmpty()) pkg else title)
      .put("subject", if (title.isEmpty()) pkg else title)
      .put("body", text)
    enqueue(obj)
  }

  companion object {
    private val queue = ArrayDeque<JSONObject>()
    private const val MAX_ITEMS = 200

    @Synchronized
    private fun enqueue(item: JSONObject) {
      if (queue.size >= MAX_ITEMS) queue.removeFirst()
      queue.addLast(item)
    }

    @Synchronized
    fun drainJson(): String {
      val arr = JSONArray()
      while (queue.isNotEmpty()) arr.put(queue.removeFirst())
      return arr.toString()
    }
  }
}
