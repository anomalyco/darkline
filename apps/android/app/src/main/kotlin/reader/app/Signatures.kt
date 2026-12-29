package reader.app

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.io.ByteArrayOutputStream
import java.io.File
import kotlin.math.max
import kotlin.math.min
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import reader.app.ui.LocalTokens
import reader.app.ui.mainButtonColors
import reader.app.ui.rememberOpenSheet

/**
 * A signature kept on this device: [kind] DRAW ([strokes]: x, y pairs in the pad's dp), TYPE
 * ([text], set in the desktop's script face) or IMAGE ([image]: a PNG or JPEG file's bytes, its
 * paper taken out when placed), in [color] (ARGB; an image keeps its own). [preview]: an image's,
 * small, decoded off the main thread.
 */
class Signature(val id: String, val kind: Int, val strokes: List<FloatArray>, val text: String, val color: Int, val image: ByteArray?, val preview: ImageBitmap? = null) {
    companion object {
        const val DRAW = 0
        const val TYPE = 1
        const val IMAGE = 2

        /** The pen's width, in points on the page and dp on the pad (the desktop's). */
        const val STROKE = 2.5f

        /** The inks: the theme's light scales (the desktop's: signatures sit on paper), black at step 12 and blue at step 11. */
        val INKS = intArrayOf(0xFF1E2121.toInt(), 0xFF0069DB.toInt())
        val INK_NAMES = intArrayOf(R.string.colour_black, R.string.colour_blue)
    }
}

/** The signatures kept in the app's own folder: [id].json, and an image's [id].img beside it. Off the main thread. */
class SignatureLibrary(private val dir: File) {
    fun load(): List<Signature> = dir.listFiles { f -> f.name.endsWith(".json") }.orEmpty().sortedBy { it.name }.mapNotNull { f -> runCatching { read(f) }.getOrNull() }

    private fun read(f: File): Signature {
        val o = JSONObject(f.readText())
        val id = f.name.removeSuffix(".json")
        val kind = o.getInt("kind")
        val a = o.optJSONArray("strokes") ?: JSONArray()
        val strokes = List(a.length()) { i -> a.getJSONArray(i).let { s -> FloatArray(s.length()) { s.getDouble(it).toFloat() } } }
        val image = if (kind == Signature.IMAGE) File(dir, "$id.img").readBytes() else null
        return Signature(id, kind, strokes, o.optString("text"), o.getInt("color"), image, image?.let(::signaturePreview))
    }

    fun add(s: Signature) {
        dir.mkdirs()
        s.image?.let { File(dir, "${s.id}.img").writeBytes(it) }
        val o = JSONObject().put("kind", s.kind).put("text", s.text).put("color", s.color)
            .put("strokes", JSONArray().apply { for (st in s.strokes) put(JSONArray().apply { for (v in st) put(v.toDouble()) }) })
        // Whole or not at all: a half-written file isn't read back.
        val tmp = File(dir, "${s.id}.json.tmp")
        tmp.writeText(o.toString())
        tmp.renameTo(File(dir, "${s.id}.json"))
    }

    fun remove(id: String) {
        File(dir, "$id.json").delete()
        File(dir, "$id.img").delete()
    }
}

/** A picture's bytes as a signature takes them: a PNG or JPEG file at most 2000 pixels across as it is, else made one (PNG); null if it isn't a picture. */
fun signatureImage(bytes: ByteArray): ByteArray? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    val png = bytes.size > 4 && bytes[0] == 0x89.toByte() && bytes[1] == 'P'.code.toByte()
    val jpeg = bytes.size > 3 && bytes[0] == 0xFF.toByte() && bytes[1] == 0xD8.toByte()
    val side = max(bounds.outWidth, bounds.outHeight)
    if ((png || jpeg) && side <= MAX_SIDE) return bytes
    var sample = 1
    while (side / sample > MAX_SIDE) sample *= 2
    val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample }) ?: return null
    return ByteArrayOutputStream().use { out ->
        bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
        bmp.recycle()
        out.toByteArray()
    }
}

/** A picture's small preview (about [PREVIEW] pixels high). */
fun signaturePreview(bytes: ByteArray): ImageBitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    var sample = 1
    while (bounds.outHeight / (sample * 2) >= PREVIEW) sample *= 2
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })?.asImageBitmap()
}

private const val MAX_SIDE = 2000
private const val PREVIEW = 240

// The pad is paper whatever the theme: the light theme's line and faint text on white.
private val PAPER = Color.White
private val PAPER_LINE = Color(0xFFDCDFDF)
private val PAPER_FAINT = Color(0xFF8A9090)

/** A stroke as it's drawn: x, y pairs in dp, grown as the finger moves (no object a point). */
private class PadStroke {
    var pts = FloatArray(128)
    var n = 0

    fun add(x: Float, y: Float) {
        if (n > 0 && kotlin.math.hypot(x - pts[n - 2], y - pts[n - 1]) < 1.5f) return
        if (n + 2 > pts.size) pts = pts.copyOf(pts.size * 2)
        pts[n++] = x
        pts[n++] = y
    }
}

@Composable
private fun scriptFace(): FontFamily {
    val assets = LocalContext.current.assets
    return remember(assets) { FontFamily(Font("DancingScript.ttf", assets)) }
}

/** [strokes] (x, y pairs) fitted into the box, centred, in [color]. */
@Composable
private fun DrawnPreview(strokes: List<FloatArray>, color: Color, modifier: Modifier) {
    val path = remember { Path() }
    Canvas(modifier) {
        var x0 = Float.MAX_VALUE
        var y0 = Float.MAX_VALUE
        var x1 = -Float.MAX_VALUE
        var y1 = -Float.MAX_VALUE
        for (st in strokes) for (j in 0 until st.size / 2) {
            x0 = min(x0, st[j * 2]); x1 = max(x1, st[j * 2])
            y0 = min(y0, st[j * 2 + 1]); y1 = max(y1, st[j * 2 + 1])
        }
        if (x0 > x1) return@Canvas
        val k = min(size.width / max(1f, x1 - x0), size.height / max(1f, y1 - y0))
        val ox = (size.width - (x1 - x0) * k) / 2
        val oy = (size.height - (y1 - y0) * k) / 2
        for (st in strokes) {
            path.reset()
            for (j in 0 until st.size / 2) {
                val x = ox + (st[j * 2] - x0) * k
                val y = oy + (st[j * 2 + 1] - y0) * k
                if (j == 0) path.moveTo(x, y) else path.lineTo(x, y)
            }
            drawPath(path, color, style = Stroke(width = max(1.5f, Signature.STROKE * density * k / 2), cap = StrokeCap.Round, join = StrokeJoin.Round))
        }
    }
}

/** A kept signature as it looks, in its box. */
@Composable
internal fun SignaturePreview(s: Signature, modifier: Modifier) {
    when (s.kind) {
        Signature.DRAW -> DrawnPreview(s.strokes, Color(s.color), modifier)
        Signature.TYPE -> Box(modifier, contentAlignment = Alignment.Center) {
            Text(s.text, fontFamily = scriptFace(), fontSize = 26.sp, color = Color(s.color), maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        else -> s.preview?.let { Image(it, null, modifier, contentScale = ContentScale.Fit) }
    }
}

@Composable
private fun PaperBox(modifier: Modifier, content: @Composable BoxScope.() -> Unit) {
    val t = LocalTokens.current
    Box(modifier.clip(RoundedCornerShape(8.dp)).background(PAPER).border(1.dp, t.border, RoundedCornerShape(8.dp)), contentAlignment = Alignment.Center, content = content)
}

/**
 * Sign: the signatures kept on this device (a tap places one; each can be deleted), and a new
 * one drawn, typed or from a picture, kept and placed when saved. Shown complete at once.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SignSheet(saved: List<Signature>?, onPlace: (Signature) -> Unit, onKeep: (Signature) -> Unit, onForget: (Signature) -> Unit, onDismiss: () -> Unit, onViewSignatures: (() -> Unit)? = null) {
    val t = LocalTokens.current
    var asked by remember { mutableStateOf(false) }
    val creating = asked || saved?.isEmpty() == true
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        val body: @Composable () -> Unit = {
            if (creating) {
                NewSignature(onCancel = { if (saved.isNullOrEmpty()) onDismiss() else asked = false }, onSave = onKeep)
            } else {
                Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 16.dp)) {
                    Text(stringResource(R.string.signatures), style = MaterialTheme.typography.titleMedium, color = t.text)
                    Spacer(Modifier.height(12.dp))
                    saved.orEmpty().forEachIndexed { i, s ->
                        val name = stringResource(R.string.signature_n, i + 1)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            PaperBox(Modifier.weight(1f).height(56.dp).clickable(role = Role.Button) { onPlace(s) }.semantics { contentDescription = name }) {
                                SignaturePreview(s, Modifier.padding(horizontal = 12.dp, vertical = 8.dp).fillMaxSize())
                            }
                            IconButton(onClick = { onForget(s) }, modifier = Modifier.size(48.dp)) {
                                Icon(painterResource(R.drawable.ic_trash), stringResource(R.string.delete_signature), Modifier.size(20.dp), tint = t.icon)
                            }
                        }
                        Spacer(Modifier.height(8.dp))
                    }
                    Text(stringResource(R.string.kept_on_device), style = MaterialTheme.typography.bodySmall, color = t.textMuted)
                    Spacer(Modifier.height(8.dp))
                    TextButton(onClick = { asked = true }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.new_signature), color = t.text) }
                }
            }
        }
        Column(Modifier.fillMaxWidth().weight(1f, fill = false).verticalScroll(rememberScrollState())) {
            body()
            if (onViewSignatures != null) TextButton(
                onClick = onViewSignatures,
                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 16.dp).height(48.dp),
                shape = MaterialTheme.shapes.small,
            ) { Text(stringResource(R.string.sig_view), color = t.text) }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun NewSignature(onCancel: () -> Unit, onSave: (Signature) -> Unit) {
    val t = LocalTokens.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var mode by remember { mutableIntStateOf(Signature.DRAW) }
    var ink by remember { mutableIntStateOf(0) }
    var name by remember { mutableStateOf("") }
    var image by remember { mutableStateOf<ByteArray?>(null) }
    var preview by remember { mutableStateOf<ImageBitmap?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    val strokes = remember { ArrayList<PadStroke>() }
    // Bumped as the finger draws: the pad redraws (the strokes aren't state themselves).
    var drawn by remember { mutableIntStateOf(0) }
    // Read here, so what shows only with ink (Clear) or without it (Sign here) follows each stroke.
    val inked = drawn >= 0 && strokes.isNotEmpty()
    val notPicture = stringResource(R.string.not_a_picture)
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri: Uri? ->
        if (uri == null) return@rememberLauncherForActivityResult
        scope.launch {
            val read = withContext(Dispatchers.IO) {
                runCatching { context.contentResolver.openInputStream(uri)?.use { it.readBytes() } }.getOrNull()?.let(::signatureImage)?.let { it to signaturePreview(it) }
            }
            if (read == null) {
                error = notPicture
            } else {
                image = read.first
                preview = read.second
                error = null
            }
        }
    }
    val choose = { pick.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
    val color = Color(Signature.INKS[ink])
    val needDrawing = stringResource(R.string.sign_need_drawing)
    val needName = stringResource(R.string.sign_need_name)
    val needImage = stringResource(R.string.sign_need_image)

    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(stringResource(R.string.new_signature), style = MaterialTheme.typography.titleMedium, color = t.text)
        val from = stringResource(R.string.signature_from)
        SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth().semantics { contentDescription = from }) {
            listOf(R.string.draw, R.string.type, R.string.image).forEachIndexed { i, label ->
                SegmentedButton(
                    selected = mode == i,
                    onClick = {
                        mode = i
                        error = null
                    },
                    // As the Contents sheet's tabs: the controls' radius, the selected one's fill neutral.
                    shape = SegmentedButtonDefaults.itemShape(i, 3, MaterialTheme.shapes.small),
                    colors = SegmentedButtonDefaults.colors(activeContainerColor = t.layer03, activeContentColor = t.text, inactiveContainerColor = t.bgBase, inactiveContentColor = t.textMuted, activeBorderColor = t.border, inactiveBorderColor = t.border),
                    icon = {},
                ) { Text(stringResource(label), maxLines = 1, autoSize = TextAutoSize.StepBased(minFontSize = 8.sp, maxFontSize = 14.sp)) }
            }
        }
        if (mode == Signature.TYPE) {
            OutlinedTextField(
                value = name,
                onValueChange = {
                    name = it
                    error = null
                },
                modifier = Modifier.fillMaxWidth(),
                label = { Text(stringResource(R.string.sign_name)) },
                placeholder = { Text(stringResource(R.string.your_name)) },
                singleLine = true,
            )
        }
        val padLabel = stringResource(R.string.signature_pad)
        PaperBox(Modifier.fillMaxWidth().height(150.dp)) {
            when (mode) {
                Signature.DRAW -> {
                    val path = remember { Path() }
                    Canvas(
                        Modifier.fillMaxSize().semantics { contentDescription = padLabel }.pointerInput(Unit) {
                            awaitEachGesture {
                                val down = awaitFirstDown()
                                down.consume()
                                val st = PadStroke()
                                st.add(down.position.x / density, down.position.y / density)
                                strokes += st
                                error = null
                                drawn++
                                while (true) {
                                    val ev = awaitPointerEvent()
                                    val c = ev.changes.firstOrNull { it.id == down.id } ?: break
                                    for (h in c.historical) st.add(h.position.x / density, h.position.y / density)
                                    st.add(c.position.x / density, c.position.y / density)
                                    c.consume()
                                    drawn++
                                    if (!c.pressed) break
                                }
                            }
                        },
                    ) {
                        // The line one signs on, as on the desktop's pad.
                        val base = size.height * 0.775f
                        drawLine(PAPER_LINE, Offset(24.dp.toPx(), base), Offset(size.width - 24.dp.toPx(), base), 1.dp.toPx())
                        if (drawn < 0) return@Canvas // read: a stroke's every point redraws the pad
                        val w = Signature.STROKE.dp.toPx()
                        for (st in strokes) {
                            if (st.n == 2) {
                                drawCircle(color, w / 2, Offset(st.pts[0] * density, st.pts[1] * density))
                                continue
                            }
                            path.reset()
                            for (j in 0 until st.n / 2) {
                                val x = st.pts[j * 2] * density
                                val y = st.pts[j * 2 + 1] * density
                                if (j == 0) path.moveTo(x, y) else path.lineTo(x, y)
                            }
                            drawPath(path, color, style = Stroke(width = w, cap = StrokeCap.Round, join = StrokeJoin.Round))
                        }
                    }
                    if (!inked) {
                        Text(
                            stringResource(R.string.sign_here),
                            Modifier.align(Alignment.BottomStart).padding(start = 24.dp, bottom = 12.dp),
                            style = MaterialTheme.typography.bodySmall,
                            color = PAPER_FAINT,
                        )
                    }
                }
                Signature.TYPE -> {
                    if (name.isBlank()) Text(stringResource(R.string.typed_empty), style = MaterialTheme.typography.bodySmall, color = PAPER_FAINT)
                    else Text(name, Modifier.padding(horizontal = 16.dp), fontFamily = scriptFace(), fontSize = 44.sp, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                else -> Box(Modifier.fillMaxSize().clickable(role = Role.Button, onClick = choose), contentAlignment = Alignment.Center) {
                    val p = preview
                    if (p != null) Image(p, null, Modifier.padding(12.dp).fillMaxSize(), contentScale = ContentScale.Fit)
                    else Text(stringResource(R.string.image_empty), Modifier.padding(16.dp), style = MaterialTheme.typography.bodySmall, color = PAPER_FAINT)
                }
            }
        }
        // What Save signature says when there's nothing to save yet (it stays a button that answers).
        error?.let { FieldError(it) }
        if (mode == Signature.IMAGE) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.image_note), Modifier.weight(1f), style = MaterialTheme.typography.bodySmall, color = t.textMuted)
                TextButton(onClick = choose, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.choose_image), color = t.text) }
            }
        } else {
            val inkLabel = stringResource(R.string.ink)
            Row(Modifier.selectableGroup().semantics { contentDescription = inkLabel }) {
                Signature.INKS.forEachIndexed { i, c ->
                    val label = stringResource(Signature.INK_NAMES[i])
                    Box(Modifier.size(48.dp).selectable(ink == i, role = Role.RadioButton) { ink = i }.semantics { contentDescription = label }, contentAlignment = Alignment.Center) {
                        // Outlined too, so a dark ink shows on a dark sheet.
                        Box(Modifier.size(28.dp).border(2.dp, if (ink == i) t.text else Color.Transparent, CircleShape).padding(4.dp).clip(CircleShape).background(Color(c)).border(1.dp, t.borderStrong, CircleShape))
                    }
                }
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            // Clear only once there's something to clear.
            if (mode == Signature.DRAW && inked) {
                TextButton(onClick = {
                    strokes.clear()
                    drawn++
                }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.clear), color = t.text) }
            }
            Spacer(Modifier.weight(1f))
            TextButton(onClick = onCancel, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel), color = t.text) }
            Spacer(Modifier.width(8.dp))
            Button(colors = mainButtonColors(), onClick = {
                val id = System.currentTimeMillis().toString()
                val c = Signature.INKS[ink]
                when (mode) {
                    Signature.DRAW -> if (strokes.isEmpty()) error = needDrawing else onSave(Signature(id, Signature.DRAW, strokes.map { it.pts.copyOf(it.n) }, "", c, null))
                    Signature.TYPE -> if (name.isBlank()) error = needName else onSave(Signature(id, Signature.TYPE, emptyList(), name.trim(), c, null))
                    else -> image.let { if (it == null) error = needImage else onSave(Signature(id, Signature.IMAGE, emptyList(), "", c, it, preview)) }
                }
            }, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save_signature)) }
        }
    }
}
