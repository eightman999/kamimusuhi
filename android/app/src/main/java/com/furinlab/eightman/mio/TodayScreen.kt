package com.furinlab.eightman.mio

import android.content.ActivityNotFoundException
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Locale

internal fun dailyLine(info: Today): String {
    val questions = info.goals.count { it.state == "escalated" }
    val decisions = questions + info.approvals.size
    val articles = info.posts.count { !it.read }
    return when {
        decisions > 0 -> "確認を待っていることが\n${decisions}件あります。"
        articles > 0 -> "未読の記事が${articles}件。\n一緒に見てみる？"
        info.goals.any { it.state == "active" } -> "進めている作業を\nここで確認できます。"
        else -> "少しお話ししませんか？"
    }
}

@Composable
fun TodayScreen(vm: MioViewModel) {
    val info = vm.today
    var allJobs by remember { mutableStateOf(false) }
    val controls = !vm.busy && !vm.loading && vm.loadError == null
    LazyColumn(
        Modifier.fillMaxSize(), contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            val date = LocalDate.now().format(DateTimeFormatter.ofPattern("M月d日  E曜日", Locale.JAPAN))
            Hero(greeting(), info?.let(::dailyLine) ?: if (vm.loading) "新着を確認しています" else "会話はここから開けます", date)
        }
        item {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Button(onClick = { vm.navigate(Page.CHAT) }, modifier = Modifier.weight(1f).heightIn(min = 50.dp)) {
                    Icon(Icons.Rounded.ChatBubbleOutline, null, Modifier.size(19.dp))
                    Spacer(Modifier.width(8.dp))
                    Text("澪と話す")
                }
                FilledTonalButton(onClick = { vm.open("voice", null) }, modifier = Modifier.heightIn(min = 50.dp)) {
                    Icon(Icons.Rounded.MicNone, null, Modifier.size(20.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("音声入力")
                }
            }
        }
        if (info == null) return@LazyColumn
        val waiting = info.goals.filter { it.state == "escalated" }
        if (info.approvals.isNotEmpty() || waiting.isNotEmpty()) {
            item { Heading("確認待ち", Icons.Rounded.NotificationsNone) }
            items(info.approvals, key = { "approval-" + it.id }) { approval ->
                ApprovalCard(vm, approval, controls)
            }
            items(waiting, key = { "ask-" + it.id }) { goal -> GoalCard(vm, goal, controls) }
        }
        val jobs = info.goals.filter { it.state != "escalated" && it.state != "abandoned" }
        if (jobs.isNotEmpty()) {
            item { Heading("作業の続き", Icons.Rounded.TaskAlt) }
            items(if (allJobs) jobs else jobs.take(3), key = { "job-" + it.id }) { goal -> GoalCard(vm, goal, controls) }
            if (jobs.size > 3) item {
                TextButton(onClick = { allJobs = !allJobs }) {
                    Text(if (allJobs) "3件だけ表示" else "すべての作業を見る（${jobs.size}件）")
                }
            }
        }
        item { Heading("澪のフィード", Icons.Rounded.AutoAwesome) }
        if (info.posts.isEmpty()) item { Panel { Caption("まだ記事はありません。新しい記事が届くとここに表示されます。") } }
        items(info.posts.sortedBy { it.read }, key = { "post-" + it.id }) { post ->
            PostCard(vm, post, controls)
        }
    }
}

@Composable
private fun Heading(label: String, icon: ImageVector) {
    Row(Modifier.padding(start = 3.dp, top = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(icon, null, Modifier.size(21.dp), tint = MaterialTheme.colorScheme.primary)
        Spacer(Modifier.width(8.dp))
        Text(label, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
    }
}

@Composable
private fun ApprovalCard(vm: MioViewModel, approval: Approval, enabled: Boolean) {
    var reviewing by remember(approval) { mutableStateOf(false) }
    Panel {
        Caption("実行の承認")
        Text(approval.title, fontWeight = FontWeight.Bold)
        TextButton(onClick = { reviewing = true }) { Text("実行内容を確認") }
    }
    if (reviewing) {
        AlertDialog(
            onDismissRequest = { reviewing = false },
            title = { Text("実行前の確認") },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("承認すると、以下の操作がサーバー上で実行されます。")
                    Text(vm.base)
                    Text(approval.title, fontWeight = FontWeight.Bold)
                    Caption("依頼ID  ${approval.id}")
                    SelectionContainer { Text(approval.arguments, fontFamily = FontFamily.Monospace, fontSize = 14.sp) }
                }
            },
            confirmButton = {
                Button(onClick = { reviewing = false; vm.decide(approval, true) }, enabled = enabled) {
                    Text("承認して実行")
                }
            },
            dismissButton = {
                Row {
                    TextButton(onClick = { reviewing = false }) { Text("戻る") }
                    TextButton(onClick = { reviewing = false; vm.decide(approval, false) }, enabled = enabled) {
                        Text("却下", color = MaterialTheme.colorScheme.error)
                    }
                }
            },
        )
    }
}

@Composable
private fun GoalCard(vm: MioViewModel, goal: Goal, enabled: Boolean) {
    var answer by remember(goal.id, goal.question) { mutableStateOf("") }
    Panel {
        val label = when (goal.state) {
            "escalated" -> "澪からの質問"
            "done" -> "完了"
            "active" -> "進行中"
            "sleeping" -> "待機中"
            else -> "状態を確認"
        }
        Caption(label)
        Text(goal.goal, fontWeight = FontWeight.Bold, lineHeight = 24.sp)
        if (goal.detail.isNotBlank()) SelectionContainer { Text(goal.detail, lineHeight = 22.sp) }
        if (goal.state == "escalated") {
            goal.question?.let { Text(it, color = MaterialTheme.colorScheme.primary, fontWeight = FontWeight.Medium) }
            OutlinedTextField(answer, { answer = it }, modifier = Modifier.fillMaxWidth(),
                label = { Text("澪への回答") }, maxLines = 5)
            Button(onClick = { vm.resume(goal, answer) }, enabled = enabled && answer.isNotBlank()) {
                Text("回答して再開")
            }
        } else {
            TextButton(onClick = { vm.addToDraft("「${goal.goal}」の続きについて相談したい。") }) {
                Text("続きを相談")
            }
        }
    }
}

@Composable
private fun PostCard(vm: MioViewModel, post: Post, enabled: Boolean) {
    var expanded by remember(post.id) { mutableStateOf(false) }
    val browser = LocalUriHandler.current
    Panel {
        if (!post.read) Text("未読", color = MaterialTheme.colorScheme.primary,
            fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium)
        Text(post.title, fontWeight = FontWeight.Bold, fontSize = 18.sp, lineHeight = 26.sp)
        SelectionContainer {
            Text(remember(post.body) { renderMioText(post.body) }, maxLines = if (expanded) Int.MAX_VALUE else 3, overflow = TextOverflow.Ellipsis, lineHeight = 23.sp)
        }
        if (expanded) {
            post.why?.let { Caption(it) }
            for (url in post.sources) {
                TextButton(onClick = {
                    try {
                        browser.openUri(url)
                    } catch (_: ActivityNotFoundException) {
                        vm.notice = "ブラウザが見つかりません。"
                    } catch (_: IllegalArgumentException) {
                        vm.notice = "このリンクは開けません。"
                    }
                }) {
                    Icon(Icons.AutoMirrored.Rounded.OpenInNew, "出典を開く", Modifier.size(16.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(url, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
            }
        }
        Row {
            TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "折りたたむ" else "記事を読む") }
            if (!post.read) TextButton(onClick = { vm.markRead(post) }, enabled = enabled) { Text("既読") }
            Spacer(Modifier.weight(1f))
            TextButton(onClick = {
                val excerpt = post.body.take(1000)
                vm.addToDraft("澪のフィードの「${post.title}」について相談したい。\n\n記事の抜粋\n$excerpt")
            }) { Text("澪と話す") }
        }
    }
}
