package dev.ytdlprs

import android.os.Bundle
import android.os.Environment
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

private const val DEFAULT_SELECTOR = "bv*+ba/b"

private val Bg = Color(0xFF0B1220)
private val SurfaceC = Color(0xFF0F1728)
private val Raised = Color(0xFF1B2336)
private val Border = Color(0xFF2A3548)
private val Fg = Color(0xFFE8EEF7)
private val Muted = Color(0xFF94A3B8)
private val Accent = Color(0xFF22C55E)
private val Warn = Color(0xFFF59E0B)
private val Danger = Color(0xFFEF4444)

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val shared = intent
            ?.takeIf { it.action == android.content.Intent.ACTION_SEND }
            ?.getStringExtra(android.content.Intent.EXTRA_TEXT)
            ?.let(::firstUrl)
            .orEmpty()

        setContent {
            YtdlpTheme {
                HomeScreen(initialUrl = shared)
            }
        }
    }
}

private fun firstUrl(text: String): String {
    val start = text.indexOf("http")
    if (start < 0) return text.trim()
    return text.substring(start).trim().split(Regex("\\s+")).first()
}

@Composable
private fun YtdlpTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = darkColorScheme(
            primary = Accent,
            onPrimary = Color(0xFF07130A),
            background = Bg,
            onBackground = Fg,
            surface = SurfaceC,
            onSurface = Fg,
            surfaceVariant = Raised,
            onSurfaceVariant = Muted,
            outline = Border,
            error = Danger,
        ),
        content = content,
    )
}

data class MediaFormat(
    val id: String,
    val ext: String,
    val height: Int?,
    val fps: Float?,
    val codecs: String,
    val size: Long?,
    val protocol: String,
) {
    fun quality(): String = when {
        height != null && fps != null -> "${height}p${fps.toInt()}"
        height != null -> "${height}p"
        codecs == "audio" -> "audio"
        else -> "-"
    }
}

data class Probe(
    val title: String,
    val extractor: String,
    val formats: List<MediaFormat>,
    val selectedIds: List<String>,
    val merge: Boolean,
    val container: String,
    val error: String?,
)

fun parseProbe(raw: String): Probe {
    val root = JSONObject(raw)
    val error = if (root.isNull("error")) null else root.optString("error").ifBlank { null }

    val formats = mutableListOf<MediaFormat>()
    val array = root.optJSONArray("formats") ?: JSONArray()
    for (index in 0 until array.length()) {
        val item = array.getJSONObject(index)
        formats += MediaFormat(
            id = item.optString("id"),
            ext = item.optString("ext"),
            height = if (item.isNull("height")) null else item.optInt("height"),
            fps = if (item.isNull("fps")) null else item.optDouble("fps").toFloat(),
            codecs = item.optString("codecs"),
            size = if (item.isNull("size")) null else item.optLong("size"),
            protocol = item.optString("protocol"),
        )
    }

    val selection = root.optJSONObject("selection")
    val videoId = selection?.takeUnless { it.isNull("video_id") }?.optString("video_id")
    val audioId = selection?.takeUnless { it.isNull("audio_id") }?.optString("audio_id")

    return Probe(
        title = root.optString("title"),
        extractor = root.optString("extractor"),
        formats = formats,
        selectedIds = listOfNotNull(videoId, audioId),
        merge = selection?.optBoolean("requires_merge") ?: false,
        container = selection?.optString("container").orEmpty(),
        error = error,
    )
}

@Composable
private fun HomeScreen(initialUrl: String) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var url by rememberSaveable { mutableStateOf(initialUrl) }
    var selector by rememberSaveable { mutableStateOf(DEFAULT_SELECTOR) }
    var probe by remember { mutableStateOf<Probe?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var savedPath by remember { mutableStateOf<String?>(null) }

    val formats = probe?.formats.orEmpty()
    val status = when {
        error != null -> "error" to Danger
        busy -> "working" to Warn
        savedPath != null -> "saved" to Accent
        formats.isNotEmpty() -> "ready" to Accent
        else -> "idle" to Muted
    }

    fun fetch() {
        val target = url.trim()
        if (target.isEmpty() || busy) return
        busy = true
        error = null
        savedPath = null
        probe = null
        scope.launch {
            val raw = withContext(Dispatchers.IO) {
                runCatching { NativeEngine.probeJson(target) }
                    .getOrElse {
                        JSONObject().put("error", it.message ?: "native call failed").toString()
                    }
            }
            val parsed = runCatching { parseProbe(raw) }.getOrNull()
            if (parsed == null) {
                error = "Could not read the engine response."
            } else {
                probe = parsed
                error = parsed.error
            }
            busy = false
        }
    }

    fun download() {
        if (busy || formats.isEmpty()) return
        val target = url.trim()
        val effective = selector.trim().ifBlank { DEFAULT_SELECTOR }
        val dir = (context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
            ?: File(context.filesDir, "downloads")).apply { mkdirs() }
        busy = true
        error = null
        savedPath = null
        scope.launch {
            val raw = withContext(Dispatchers.IO) {
                runCatching { NativeEngine.download(target, effective, dir.absolutePath) }
                    .getOrElse {
                        JSONObject()
                            .put("ok", false)
                            .put("error", it.message ?: "native call failed")
                            .toString()
                    }
            }
            val result = runCatching { JSONObject(raw) }.getOrNull()
            if (result?.optBoolean("ok") == true) {
                savedPath = result.optString("path")
            } else {
                error = result?.optString("error") ?: "Download failed."
            }
            busy = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Bg)
            .safeDrawingPadding()
            .imePadding()
            .padding(horizontal = 16.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 10.dp, bottom = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                "ytdlp",
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                fontSize = 19.sp,
                color = Fg,
            )
            Text(
                "rs",
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                fontSize = 19.sp,
                color = Accent,
            )
            Spacer(Modifier.width(12.dp))
            Text(status.first, fontSize = 12.sp, color = Muted)
            Spacer(Modifier.weight(1f))
            Box(Modifier.size(7.dp).clip(CircleShape).background(status.second))
        }

        Row(verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(
                value = url,
                onValueChange = { url = it },
                singleLine = true,
                modifier = Modifier.weight(1f),
                placeholder = { Text("Paste a link", fontSize = 13.sp) },
                textStyle = LocalTextStyle.current.copy(fontSize = 13.sp),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { fetch() }),
                shape = RoundedCornerShape(10.dp),
            )
            Spacer(Modifier.width(8.dp))
            Button(
                onClick = { fetch() },
                enabled = !busy,
                modifier = Modifier.height(54.dp),
                shape = RoundedCornerShape(10.dp),
            ) {
                Text("Fetch", fontSize = 13.sp)
            }
        }

        if (busy) {
            Spacer(Modifier.height(10.dp))
            LinearProgressIndicator(
                modifier = Modifier.fillMaxWidth().height(2.dp),
                color = Accent,
                trackColor = Border,
            )
        }

        error?.let { message ->
            Text(
                message,
                color = Danger,
                fontSize = 12.sp,
                modifier = Modifier.padding(top = 10.dp),
            )
        }

        probe?.let { current ->
            if (current.title.isNotEmpty()) {
                Text(
                    current.title,
                    color = Fg,
                    fontSize = 13.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 12.dp),
                )
                Row {
                    Text(
                        "${current.formats.size} formats · ${current.extractor}",
                        fontSize = 11.sp,
                        color = Muted,
                        modifier = Modifier.weight(1f),
                    )
                    if (current.merge) {
                        Text(
                            "MERGE · ${current.container}",
                            fontSize = 11.sp,
                            color = Warn,
                        )
                    }
                }
            }
        }

        LazyColumn(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .padding(top = 8.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            itemsIndexed(formats) { _, format ->
                val selected = format.id == selector.trim() ||
                    (selector.trim() == DEFAULT_SELECTOR && format.id in probe?.selectedIds.orEmpty())
                FormatRow(format = format, selected = selected) {
                    selector = format.id
                }
            }
        }

        HorizontalDivider(color = Border)

        Text(
            "FORMAT SELECTOR",
            fontSize = 10.sp,
            color = Muted,
            modifier = Modifier.padding(top = 12.dp, bottom = 6.dp),
        )
        OutlinedTextField(
            value = selector,
            onValueChange = { selector = it },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
            textStyle = LocalTextStyle.current.copy(
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
            ),
            shape = RoundedCornerShape(10.dp),
        )

        Spacer(Modifier.height(10.dp))
        Button(
            onClick = { download() },
            enabled = !busy && formats.isNotEmpty(),
            modifier = Modifier.fillMaxWidth().height(54.dp),
            shape = RoundedCornerShape(10.dp),
        ) {
            Text(if (busy) "Working…" else "Download", fontSize = 15.sp)
        }

        savedPath?.let { path ->
            Text(
                path,
                fontSize = 11.sp,
                color = Muted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(top = 8.dp),
            )
        }

        Spacer(Modifier.height(12.dp))
    }
}

@Composable
private fun FormatRow(format: MediaFormat, selected: Boolean, onClick: () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (selected) Raised else Color.Transparent)
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            format.id,
            fontFamily = FontFamily.Monospace,
            fontSize = 12.sp,
            color = if (selected) Accent else Fg,
            modifier = Modifier.width(46.dp),
        )
        Text(
            format.quality(),
            fontSize = 12.sp,
            color = Fg,
            modifier = Modifier.width(78.dp),
        )
        Text(
            format.codecs,
            fontSize = 11.sp,
            color = Muted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Text(
            format.ext,
            fontSize = 11.sp,
            color = Muted,
            modifier = Modifier.width(38.dp),
        )
        Text(
            format.size?.let(::humanBytes) ?: "~",
            fontFamily = FontFamily.Monospace,
            fontSize = 11.sp,
            color = Muted,
        )
    }
}

private fun humanBytes(bytes: Long): String {
    var value = bytes.toDouble()
    val units = listOf("B", "KiB", "MiB", "GiB", "TiB")
    var unit = 0
    while (value >= 1024 && unit < units.lastIndex) {
        value /= 1024
        unit++
    }
    return if (unit == 0) "$bytes B" else String.format(Locale.US, "%.1f %s", value, units[unit])
}
