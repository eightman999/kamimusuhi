package com.furinlab.eightman.mio

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.Context
import android.content.Intent
import android.widget.RemoteViews

// PendingIntent identity does not include extras. Give each destination its own request code.
internal enum class Shortcut(val page: String, private val code: Int) {
    TODAY("today", 100),
    CHAT("chat", 101),
    VOICE("voice", 102);

    fun intent(context: Context): PendingIntent = PendingIntent.getActivity(
        context,
        code,
        Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            .putExtra("page", page),
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
}

class MioWidget : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        val view = RemoteViews(context.packageName, R.layout.widget_mio).apply {
            setOnClickPendingIntent(R.id.widget_today, Shortcut.TODAY.intent(context))
            setOnClickPendingIntent(R.id.widget_chat, Shortcut.CHAT.intent(context))
            setOnClickPendingIntent(R.id.widget_voice, Shortcut.VOICE.intent(context))
        }
        manager.updateAppWidget(ids, view)
    }
}
