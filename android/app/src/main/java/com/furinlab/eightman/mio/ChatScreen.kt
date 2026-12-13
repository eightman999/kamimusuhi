package com.furinlab.eightman.mio

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.MicNone
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

internal fun timeLabel(value: String?) = value?.let {
    runCatching {
        Instant.parse(it).atZone(ZoneId.systemDefault()).format(DateTimeFormatter.ofPattern("M月d日 HH:mm", Locale.JAPAN))
    }.getOrNull()
}

@Composable
fun ChatScreen(vm: MioViewModel, onVoice: () -> Unit, onSpeak: (String) -> Unit) {
    val colors = MaterialTheme.colorScheme
    val pending = vm.draft.uncertain
    val history = rememberLazyListState()
    LaunchedEffect(vm.sending) {
        if (vm.sending) history.scrollToItem(0)
    }
    Column(Modifier.fillMaxSize()) {
        LazyColumn(
            Modifier.weight(1f).fillMaxWidth().testTag("conversation"),
            state = history, reverseLayout = true, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(18.dp, Alignment.Bottom),
        ) {
            if (pending != null) item {
                Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    UserMessage(pending)
                    if (vm.sending) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                            Caption("澪が考えています", Modifier.padding(start = 10.dp))
                        }
                    } else Panel {
                        Text("送信結果を確認してください", fontWeight = FontWeight.Bold)
                        Caption("返信が届いている場合があります。履歴を更新し、必要なときだけ下書きに戻してください。")
                        Row {
                            TextButton(onClick = vm::refresh) { Text("履歴を更新") }
                            TextButton(onClick = { vm.resolveUncertain(true) }) { Text("下書きへ") }
                            TextButton(onClick = { vm.resolveUncertain(false) }) { Text("確認済み") }
                        }
                    }
                }
            }
            items(vm.turns.asReversed()) { turn -> Conversation(turn, onSpeak) }
            if (vm.turns.isEmpty() && pending == null && !vm.loading && vm.loadError == null) {
                item {
                    Panel {
                        Text("何から話そうか？", fontWeight = FontWeight.Bold, fontSize = 20.sp)
                        Caption("ほかのアプリから記事やテキストを共有して、一緒に考えることもできます。")
                        TextButton(onClick = { vm.addToDraft("最近の会話で、続きを話したいことはある？") }) {
                            Text("最近の話を振り返る")
                        }
                    }
                }
            }
        }
        Surface(color = colors.surface) {
            Row(
                Modifier.fillMaxWidth().padding(vertical = 10.dp, horizontal = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = { vm.wantVoice = true }) { Icon(Icons.Rounded.MicNone, "音声入力") }
                OutlinedTextField(
                    vm.draft.text, vm::edit, placeholder = { Text("澪に話しかける") },
                    modifier = Modifier.weight(1f).testTag("draft"), shape = RoundedCornerShape(23.dp),
                    maxLines = 5, colors = OutlinedTextFieldDefaults.colors(unfocusedBorderColor = colors.outlineVariant),
                )
                Spacer(Modifier.width(6.dp))
                FilledIconButton(
                    onClick = vm::send, enabled = vm.draft.text.isNotBlank() && pending == null && !vm.busy,
                    shape = CircleShape, modifier = Modifier.size(48.dp),
                ) { Icon(Icons.Rounded.ArrowUpward, "送信") }
            }
        }
    }
    if (vm.wantVoice && vm.incoming == null) {
        AlertDialog(
            onDismissRequest = { vm.wantVoice = false }, title = { Text("音声で入力") },
            text = { Text("端末の音声認識アプリを開きます。設定によっては音声が外部で処理されます。認識結果は下書きに追加されます。") },
            confirmButton = { TextButton(onClick = { vm.wantVoice = false; onVoice() }) { Text("話す") } },
            dismissButton = { TextButton(onClick = { vm.wantVoice = false }) { Text("やめる") } },
        )
    }
}

@Composable
private fun ColumnScope.UserMessage(text: String) {
    Surface(
        Modifier.align(Alignment.End).padding(start = 42.dp),
        shape = RoundedCornerShape(20.dp, 20.dp, 5.dp, 20.dp),
        color = MaterialTheme.colorScheme.primaryContainer,
    ) {
        SelectionContainer { Text(text, Modifier.padding(horizontal = 16.dp, vertical = 12.dp), lineHeight = 24.sp) }
    }
}

@Composable
private fun Conversation(turn: Turn, onSpeak: (String) -> Unit) {
    var expanded by remember(turn) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        timeLabel(turn.time)?.let { Caption(it, Modifier.align(Alignment.CenterHorizontally)) }
        UserMessage(turn.message)
        if (turn.kind == "answered" && turn.reply.isNotBlank()) {
            Surface(
                Modifier.fillMaxWidth().padding(end = 14.dp), shape = RoundedCornerShape(5.dp, 20.dp, 20.dp, 20.dp),
            ) {
                Column(Modifier.padding(start = 16.dp, end = 12.dp, top = 14.dp, bottom = 4.dp)) {
                    SelectionContainer { Text(remember(turn.reply) { renderMioText(turn.reply) }, lineHeight = 25.sp) }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Caption(
                            listOfNotNull(turn.model, turn.latency?.let { "%.1f秒".format(Locale.JAPAN, it / 1000.0) })
                                .joinToString(" · "),
                            Modifier.weight(1f),
                        )
                        if (turn.stages.isNotEmpty()) {
                            TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "閉じる" else "応答の内訳") }
                        }
                        IconButton(onClick = { onSpeak(turn.reply) }) {
                            Icon(Icons.AutoMirrored.Rounded.VolumeUp, "読み上げ・停止", Modifier.size(20.dp))
                        }
                    }
                    if (expanded) {
                        HorizontalDivider()
                        turn.stages.forEach { Caption(it, Modifier.padding(vertical = 4.dp)) }
                    }
                }
            }
        } else {
            Caption(when (turn.kind) {
                "refused" -> "回答が審査で却下されたため、返信はありません。"
                "failed" -> "返信の生成に失敗しました"
                "received" -> "受け付け済み・結果は未確認"
                else -> "配信未確認のため、返信は表示しません"
            })
        }
    }
}
