package com.furinlab.eightman.mio

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.edit
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import java.io.IOException
import java.util.UUID
import java.util.concurrent.TimeUnit

object DailyUpdates {
    private const val WORK = "mio.daily"
    private const val CHANNEL = "mio_updates"
    private const val NOTICE_ID = 23
    private const val PERIOD = "subscription"
    private const val CHECKPOINT = "checkpoint"

    private fun prefs(context: Context) =
        context.getSharedPreferences(WORK, Context.MODE_PRIVATE)

    private fun manager(context: Context) =
        requireNotNull(context.getSystemService(NotificationManager::class.java))

    fun enabled(context: Context): Boolean = prefs(context).contains(PERIOD)

    @Synchronized
    fun setEnabled(context: Context, enabled: Boolean) {
        val work = WorkManager.getInstance(context)
        val store = prefs(context)
        if (!enabled) {
            store.edit { clear() }
            work.cancelUniqueWork(WORK)
            manager(context).cancel(NOTICE_ID)
            return
        }
        if (MioStore(context).account() == null) return
        val subscription = store.getString(PERIOD, null) ?: UUID.randomUUID().toString()
        store.edit { putString(PERIOD, subscription) }
        manager(context).createNotificationChannel(
            NotificationChannel(
                CHANNEL,
                context.getString(R.string.widget_notice_channel),
                NotificationManager.IMPORTANCE_DEFAULT,
            ),
        )
        val job = PeriodicWorkRequestBuilder<DailyUpdateWorker>(30, TimeUnit.MINUTES)
            .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
            .setInputData(workDataOf(PERIOD to subscription))
            .build()
        work.enqueueUniquePeriodicWork(WORK, ExistingPeriodicWorkPolicy.KEEP, job)
    }

    // An in-flight request must not notify or replace the baseline after logout,
    // even if updates have already been enabled for another resident.
    @Synchronized
    private fun publish(context: Context, subscription: String, changes: DailyChanges) {
        val store = prefs(context)
        if (store.getString(PERIOD, null) != subscription) return
        val delta = changes.compare(store.getString(CHECKPOINT, null))
        if (delta.notify && manager(context).areNotificationsEnabled() &&
            (Build.VERSION.SDK_INT < 33 ||
                context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED)
        ) {
            val notice = Notification.Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.ic_notice)
                .setContentTitle(context.getString(R.string.widget_notice_title))
                .setContentText(context.getString(R.string.widget_notice_action))
                .setContentIntent(Shortcut.TODAY.intent(context))
                .setAutoCancel(true)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .build()
            manager(context).notify(NOTICE_ID, notice)
        }
        store.edit { putString(CHECKPOINT, delta.checkpoint) }
    }

    internal suspend fun poll(context: Context, params: androidx.work.Data) {
        val subscription = params.getString(PERIOD) ?: return
        if (prefs(context).getString(PERIOD, null) != subscription) return
        val account = MioStore(context).account() ?: return
        val today = MioApi(account).today()
        val changes = DailyChanges()
        today.approvals.forEach { changes.approval(it.id) }
        today.goals.forEach { changes.goal(it.id, it.state, it.question) }
        today.posts.forEach { changes.post(it.id, it.read) }
        publish(context, subscription, changes)
    }
}

class DailyUpdateWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = try {
        DailyUpdates.poll(applicationContext, inputData)
        Result.success()
    } catch (_: IOException) {
        // Keep the last successful snapshot intact. Resume normal polling after bounded retries.
        if (runAttemptCount < 2) Result.retry() else Result.failure()
    }
}
