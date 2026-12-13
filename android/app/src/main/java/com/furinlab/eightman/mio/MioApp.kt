package com.furinlab.eightman.mio

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.AutoStories
import androidx.compose.material.icons.rounded.ChatBubbleOutline
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.WbSunny
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.time.LocalTime
import kotlinx.coroutines.delay

private val light = lightColorScheme(
    background = Color(0xFFF5F7FA), onBackground = Color(0xFF172A3D),
    surface = Color.White, onSurface = Color(0xFF172A3D),
    primary = Color(0xFF006D6B), onPrimary = Color.White,
    primaryContainer = Color(0xFFD2F3ED), onPrimaryContainer = Color(0xFF005452),
    secondaryContainer = Color(0xFFE4EDF6), onSecondaryContainer = Color(0xFF28425E),
    surfaceVariant = Color(0xFFEDF1F6), onSurfaceVariant = Color(0xFF546576),
    outline = Color(0xFF738296), outlineVariant = Color(0xFFD4DFE8),
)
private val dark = darkColorScheme(
    background = Color(0xFF101822), onBackground = Color(0xFFEDF4FC),
    surface = Color(0xFF1B2734), onSurface = Color(0xFFEDF4FC),
    primary = Color(0xFF81E2D9), onPrimary = Color(0xFF003C3A),
    primaryContainer = Color(0xFF194A4B), onPrimaryContainer = Color(0xFFC4FAF2),
    secondaryContainer = Color(0xFF31445D), onSecondaryContainer = Color(0xFFE5F2FF),
    surfaceVariant = Color(0xFF243341), onSurfaceVariant = Color(0xFFB5C6D5),
    outline = Color(0xFFA1B6C8), outlineVariant = Color(0xFF344554),
)

@Composable
@OptIn(ExperimentalLayoutApi::class)
fun MioApp(vm: MioViewModel, onVoice: () -> Unit, onSpeak: (String) -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) dark else light) {
        val colors = MaterialTheme.colorScheme
        val snackbar = remember { SnackbarHostState() }
        LaunchedEffect(vm.notice) {
            val note = vm.notice ?: return@LaunchedEffect
            snackbar.showSnackbar(note, withDismissAction = true, duration = SnackbarDuration.Long)
            vm.notice = null
        }
        BackHandler(vm.connected && vm.page != Page.TODAY) { vm.navigate(Page.TODAY) }
        Scaffold(
            modifier = Modifier.imePadding(),
            snackbarHost = { SnackbarHost(snackbar) },
            bottomBar = {
                if (vm.connected && !WindowInsets.isImeVisible) {
                    NavigationBar(containerColor = colors.surface, tonalElevation = 0.dp) {
                        for (item in Page.entries) {
                            val icon = when (item) {
                                Page.TODAY -> Icons.Rounded.WbSunny
                                Page.CHAT -> Icons.Rounded.ChatBubbleOutline
                                Page.MEMORY -> Icons.Rounded.AutoStories
                                Page.SETTINGS -> Icons.Rounded.Tune
                            }
                            NavigationBarItem(
                                selected = vm.page == item,
                                onClick = { if (item != vm.page) vm.navigate(item) },
                                icon = { Icon(icon, contentDescription = null) },
                                label = { Text(item.label) },
                                modifier = Modifier.testTag("nav-" + item.name),
                                colors = NavigationBarItemDefaults.colors(
                                    indicatorColor = colors.primaryContainer,
                                    selectedIconColor = colors.primary,
                                    selectedTextColor = colors.primary,
                                ),
                            )
                        }
                    }
                }
            },
        ) { insets ->
            Box(Modifier.fillMaxSize().padding(insets), contentAlignment = Alignment.TopCenter) {
                if (!vm.ready) CircularProgressIndicator(modifier = Modifier.align(Alignment.Center))
                else if (!vm.connected) Connect(vm)
                else Column(Modifier.widthIn(max = 720.dp).fillMaxSize()) {
                    Row(
                        Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (vm.page == Page.CHAT) {
                            Portrait(42.dp, vm.sending)
                            Spacer(Modifier.width(12.dp))
                        }
                        Column(Modifier.weight(1f)) {
                            Text(
                                if (vm.page == Page.CHAT) "澪" else vm.page.label,
                                style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Bold,
                            )
                            if (vm.page == Page.CHAT || vm.page == Page.MEMORY) {
                                Caption(if (vm.sending) "考え中…" else vm.subject)
                            }
                        }
                        if (vm.page != Page.SETTINGS) {
                            IconButton(onClick = vm::refresh, enabled = !vm.loading && !vm.busy && !vm.sending) {
                                Icon(Icons.Rounded.Refresh, "更新")
                            }
                        }
                    }
                    if (vm.loading || vm.busy) LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
                    vm.loadError?.let { error ->
                        Surface(color = colors.errorContainer, shape = RoundedCornerShape(16.dp),
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                            Row(Modifier.padding(start = 14.dp, end = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                                Text("更新できませんでした。$error", modifier = Modifier.weight(1f).padding(vertical = 10.dp),
                                    style = MaterialTheme.typography.bodySmall)
                                TextButton(onClick = vm::refresh) { Text("再取得") }
                            }
                        }
                    }
                    when (vm.page) {
                        Page.TODAY -> TodayScreen(vm)
                        Page.CHAT -> ChatScreen(vm, onVoice, onSpeak)
                        Page.MEMORY -> MemoryScreen(vm)
                        Page.SETTINGS -> SettingsScreen(vm)
                    }
                }
            }
        }
        val incoming = vm.incoming
        if (vm.connected && incoming != null) {
            AlertDialog(
                onDismissRequest = { vm.resolveShare(false) },
                title = { Text("共有内容を下書きに追加") },
                text = {
                    Column(Modifier.verticalScroll(rememberScrollState())) {
                        Caption("送信先  " + vm.subject + "　送信前に編集できます。")
                        Spacer(Modifier.height(12.dp))
                        Text(incoming)
                    }
                },
                confirmButton = { TextButton(onClick = { vm.resolveShare(true) }) { Text("下書きに追加") } },
                dismissButton = { TextButton(onClick = { vm.resolveShare(false) }) { Text("やめる") } },
            )
        }
    }
}

@Composable
fun Portrait(size: Dp, thinking: Boolean = false) {
    var blink by remember { mutableStateOf(false) }
    LaunchedEffect(thinking) {
        while (true) {
            delay(if (thinking) 2000L else 5200L)
            blink = true
            delay(125)
            blink = false
        }
    }
    val tilt by animateFloatAsState(if (thinking) -6f else 0f, label = "tilt")
    Image(
        painterResource(if (blink) R.drawable.mio_avatar_blink else R.drawable.mio_avatar),
        contentDescription = null, contentScale = ContentScale.Crop,
        modifier = Modifier.size(size).clip(CircleShape).background(Color(0xFFCEE7F2))
            .graphicsLayer { rotationZ = tilt },
    )
}

@Composable
fun Caption(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, color = MaterialTheme.colorScheme.onSurfaceVariant,
        style = MaterialTheme.typography.bodySmall, lineHeight = 19.sp)
}

@Composable
fun Panel(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Surface(modifier.fillMaxWidth(), shape = RoundedCornerShape(22.dp)) {
        Column(Modifier.padding(horizontal = 18.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp), content = content)
    }
}

@Composable
fun Hero(heading: String, line: String, eyebrow: String) {
    Box(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(28.dp))
            .background(Brush.linearGradient(listOf(Color(0xFF14273D), Color(0xFF214657), Color(0xFF206B70)))),
    ) {
        Box(Modifier.matchParentSize(), contentAlignment = Alignment.CenterEnd) {
            Box(Modifier.requiredSize(192.dp).offset(x = 46.dp)
                .background(Color.White.copy(alpha = .06f), CircleShape))
        }
        Row(
            Modifier.fillMaxWidth().padding(start = 22.dp, end = 15.dp, top = 23.dp, bottom = 23.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(7.dp)) {
                Text(eyebrow, color = Color(0xFF95E6DF), fontSize = 12.sp, letterSpacing = 1.4.sp,
                    fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(heading, color = Color.White, fontWeight = FontWeight.Bold, fontSize = 23.sp, lineHeight = 31.sp)
                Text(line, color = Color(0xFFDBE9F1), fontSize = 13.sp, lineHeight = 21.sp)
            }
            Spacer(Modifier.width(6.dp))
            Portrait(102.dp)
        }
    }
}

@Composable
private fun Connect(vm: MioViewModel) {
    // Do not put credentials or shared text in a saved-instance-state Bundle.
    var url by remember { mutableStateOf("") }
    var token by remember { mutableStateOf("") }
    var subject by remember { mutableStateOf("local-user") }
    Column(
        Modifier.widthIn(max = 510.dp).fillMaxSize().verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 24.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Hero("澪とつながる", "いつもの会話の続きを、\n手のひらから。", "KAMIMUSUHI")
        Spacer(Modifier.height(4.dp))
        Text("接続先", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Bold)
        Caption("普段使っている澪のサーバーと、Web版と同じ会話IDを入力してください。")
        OutlinedTextField(
            url, { url = it }, label = { Text("サーバーURL") }, placeholder = { Text("https://…") },
            singleLine = true, enabled = !vm.busy,
            modifier = Modifier.fillMaxWidth().testTag("url"),
            shape = RoundedCornerShape(16.dp), keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
        )
        OutlinedTextField(
            token, { token = it }, label = { Text("接続トークン") }, singleLine = true,
            modifier = Modifier.fillMaxWidth().testTag("token"), enabled = !vm.busy,
            shape = RoundedCornerShape(16.dp), visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false),
        )
        OutlinedTextField(
            subject, { subject = it }, label = { Text("会話ID（subject）") }, singleLine = true,
            modifier = Modifier.fillMaxWidth().testTag("subject"), enabled = !vm.busy,
            shape = RoundedCornerShape(16.dp), keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii),
        )
        Button(
            onClick = { vm.connect(url, token, subject) },
            enabled = !vm.busy && token.isNotBlank() && subject.isNotBlank() && url.isNotBlank(),
            modifier = Modifier.fillMaxWidth().heightIn(min = 54.dp).testTag("connect"),
        ) {
            if (vm.busy) CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            else {
                Text("接続して始める", fontWeight = FontWeight.Bold)
                Spacer(Modifier.width(8.dp))
                Icon(Icons.AutoMirrored.Rounded.ArrowForward, null, Modifier.size(19.dp))
            }
        }
        Caption("履歴を確認できたときだけ、接続情報をこの端末で暗号化して保存します。通知は設定で選べます。")
        if (vm.incoming != null) Caption("共有した内容は接続後に確認できます。自動送信はしません。")
    }
}

internal fun greeting(hour: Int = LocalTime.now().hour): String = when (hour) {
    in 5..10 -> "おはよう"
    in 11..17 -> "こんにちは"
    else -> "こんばんは"
}
