package com.furinlab.eightman.mio

import android.Manifest
import android.app.NotificationManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleResumeEffect
import java.io.IOException

@Composable
fun MemoryScreen(vm: MioViewModel) {
    var query by remember { mutableStateOf("") }
    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)) {
        item {
            Caption("この会話に紐づく最近の記憶です。訂正したい内容は、下書きにして澪に伝えられます。")
            Spacer(Modifier.height(12.dp))
            OutlinedTextField(query, { query = it }, modifier = Modifier.fillMaxWidth(), singleLine = true,
                leadingIcon = { Icon(Icons.Rounded.Search, null) }, placeholder = { Text("記憶を検索") })
        }
        val matches = vm.memories.filter { it.body.contains(query.trim(), ignoreCase = true) }
        if (matches.isEmpty() && !vm.loading && vm.loadError == null) item {
            Panel { Text(if (query.isBlank()) "この会話に記憶はまだありません。" else "一致する記憶はありません。") }
        }
        items(matches) { memory ->
            Panel {
                val category = if (memory.category == "episodic") "出来事" else "関係性"
                Caption(listOfNotNull(category, timeLabel(memory.time), memory.evidence?.let { "根拠 ${it}件" })
                    .joinToString("   ·   "))
                SelectionContainer { Text(memory.body, lineHeight = 24.sp) }
                TextButton(onClick = { vm.addToDraft("この記憶について訂正したいです。\n「${memory.body}」\n\n正しくは、") }) {
                    Text("訂正を相談")
                }
            }
        }
    }
}

@Composable
fun SettingsScreen(vm: MioViewModel) {
    val context = LocalContext.current
    val manager = remember { checkNotNull(context.getSystemService(NotificationManager::class.java)) }
    var notifications by remember { mutableStateOf(DailyUpdates.enabled(context)) }
    var permitted by remember { mutableStateOf(manager.areNotificationsEnabled()) }
    var confirming by remember { mutableStateOf(false) }
    LifecycleResumeEffect(Unit) {
        permitted = manager.areNotificationsEnabled()
        onPauseOrDispose { }
    }
    fun setUpdates(value: Boolean) {
        try {
            DailyUpdates.setEnabled(context, value)
            notifications = DailyUpdates.enabled(context)
            permitted = manager.areNotificationsEnabled()
        } catch (_: IOException) {
            vm.notice = "接続情報を読み込めず、通知の設定を変更できませんでした。"
        }
    }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted && vm.connected) setUpdates(true) else vm.notice = "通知はオフのままです。"
    }
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Panel {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Portrait(58.dp)
                Spacer(Modifier.width(14.dp))
                Column {
                    Text(vm.subject, fontWeight = FontWeight.Bold)
                    Caption(vm.base)
                }
            }
            HorizontalDivider(Modifier.padding(vertical = 8.dp))
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("澪からの通知", fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
                Switch(checked = notifications, onCheckedChange = { value ->
                    if (value && Build.VERSION.SDK_INT >= 33 &&
                        context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
                    ) permission.launch(Manifest.permission.POST_NOTIFICATIONS)
                    else setUpdates(value)
                })
            }
            Caption("承認待ち、澪からの質問、作業の完了、未読記事を約30分ごとに確認します。初回は通知せず、以降は本文を隠して新着だけをお知らせします。")
            if (!permitted) {
                TextButton(onClick = {
                    context.startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                        .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName))
                }) { Text("端末の通知設定を開く") }
            }
        }
        Panel {
            Text("この端末について", fontWeight = FontWeight.Bold)
            Caption("トークンと下書きは端末で暗号化されます。会話履歴と記憶はサーバーから取得します。「今日」の承認や作業、記事はサーバー全体の情報です。")
            Caption("ホーム画面のウィジェットから、今日の確認・メッセージ・音声入力を開けます。")
            TextButton(onClick = { confirming = true }, enabled = !vm.busy && !vm.sending) {
                Text("接続を解除", color = MaterialTheme.colorScheme.error)
            }
        }
    }
    if (confirming) {
        AlertDialog(
            onDismissRequest = { confirming = false }, title = { Text("接続を解除しますか？") },
            text = { Text("この端末の接続情報と下書きが消え、通知が止まります。サーバー上の会話と記憶は残ります。") },
            confirmButton = { TextButton(onClick = { confirming = false; vm.disconnect() }) { Text("解除する") } },
            dismissButton = { TextButton(onClick = { confirming = false }) { Text("戻る") } },
        )
    }
}
