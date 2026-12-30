package reader.app

import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.provider.OpenableColumns
import android.text.format.DateFormat
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.io.ByteArrayOutputStream
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.LocalTokens
import reader.app.ui.NeutralButton
import reader.engine.StampLibrary
import reader.ffi.Native
import reader.app.ui.fadedVerticalScroll
import reader.app.ui.scrollEdgeFade

/** The stamps one has made (one library for the app, the desktop's and iOS's format) and today's date as the app's language writes it. */
object Stamping {
    @Volatile private var lib: StampLibrary? = null

    fun library(context: Context): StampLibrary? = lib ?: synchronized(this) {
        lib ?: StampLibrary.open(File(context.applicationContext.filesDir, "stamps")).also { lib = it }
    }

    /** Today as the app's language writes a date ("1 Dec 2026", "1. Dez. 2026"): ICU's patterns, a four-digit year. */
    fun today(): String = Locale.getDefault().let { l -> SimpleDateFormat(DateFormat.getBestDateTimePattern(l, "yMMMd"), l).format(Date()) }

    /** The desktop's colours for words of one's own, and their names. */
    val COLOURS = listOf(floatArrayOf(0.18f, 0.54f, 0.24f) to R.string.colour_green, floatArrayOf(0.75f, 0.22f, 0.17f) to R.string.colour_red, floatArrayOf(0.18f, 0.39f, 0.77f) to R.string.colour_blue, floatArrayOf(0.48f, 0.25f, 0.65f) to R.string.colour_purple, floatArrayOf(0.2f, 0.2f, 0.2f) to R.string.colour_black)

    /** Whether an image has transparency of its own (a seal saved on nothing): kept, else its paper is taken out. */
    fun transparent(bytes: ByteArray): Boolean = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.hasAlpha() == true

    /** The most a picked image or a stamps file is read to: past it, it isn't (a provider's file can be any size). */
    const val MAX_READ = 32L shl 20

    /** [uri]'s bytes, at most [MAX_READ] (null: more, or unreadable). Off the main thread: it's another app's provider. */
    fun read(context: Context, uri: Uri): ByteArray? = runCatching {
        context.contentResolver.openInputStream(uri)?.use { input ->
            val out = ByteArrayOutputStream()
            val buf = ByteArray(1 shl 16)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                if (out.size() + n > MAX_READ) return@use null
                out.write(buf, 0, n)
            }
            out.toByteArray()
        }
    }.getOrNull()
}

/** A picked file's name without its extension ("acme-seal"), as Files shows it; empty when it has none. */
private fun displayName(context: Context, uri: Uri): String =
    runCatching {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c -> if (c.moveToFirst()) c.getString(0) else null }
    }.getOrNull().orEmpty().substringBeforeLast('.')

private val STANDARD_WORDS = mapOf(
    "approved" to R.string.stamp_approved, "rejected" to R.string.stamp_rejected, "draft" to R.string.stamp_draft, "final" to R.string.stamp_final,
    "confidential" to R.string.stamp_confidential, "received" to R.string.stamp_received, "reviewed" to R.string.stamp_reviewed, "for-comment" to R.string.stamp_for_comment,
)

private class Cell(val key: String, val label: String, val mine: Boolean)

/**
 * Add ▸ Stamp: a Material bottom sheet, the person's own stamps first (when there are any), then the
 * standard ones, every cell the same size and every stamp drawn at the same height; a tap places one.
 * New, in its header, opens a second sheet: where a new stamp comes from.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun StampsSheet(model: ReaderModel, page: Int, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val resources = LocalResources.current
    val t = LocalTokens.current
    val lib = remember { Stamping.library(context) }
    var version by remember { mutableIntStateOf(0) }
    var newFrom by remember { mutableStateOf(false) }
    var writing by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    var deleting by remember { mutableStateOf<Cell?>(null) }
    val scope = rememberCoroutineScope()
    val cantUse = stringResource(R.string.stamps_cant_use, "%s")
    val cells = remember(version) {
        val mine = lib?.mine().orEmpty().map { Cell(it.id, it.label, true) }
        mine + StampLibrary.STANDARD.map { Cell(it, resources.getString(STANDARD_WORDS.getValue(it)), false) }
    }
    val mineCount = cells.count { it.mine }

    fun place(key: String) {
        onDismiss()
        model.placeStamp(key, page)
    }

    /** An image made a stamp and placed: its paper taken out unless it has transparency of its own, or [paperOut] says. */
    fun take(bytes: ByteArray?, label: String, paperOut: Boolean?) {
        val l = lib ?: return
        if (bytes == null) return
        scope.launch {
            // Called by its file's name, else "Image" in the app's language (what TalkBack says).
            val name = label.ifEmpty { resources.getString(R.string.image) }
            val status = withContext(Dispatchers.IO) { l.addImage(name, bytes, paperOut ?: !Stamping.transparent(bytes)) }
            if (status == 0) l.mine().lastOrNull()?.let { place(it.id) } else problem = cantUse.format(status.toString())
        }
    }

    val noImage = stringResource(R.string.stamps_no_image)

    /** A picked file made a stamp: read off the main thread, bounded ([Stamping.read]), [named] by its file's name. */
    fun takeFile(u: Uri, named: Boolean) {
        scope.launch {
            val (bytes, label) = withContext(Dispatchers.IO) { Stamping.read(context, u) to if (named) displayName(context, u) else "" }
            if (bytes == null) problem = noImage else take(bytes, label, null)
        }
    }

    val photo = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        uri?.let { takeFile(it, named = false) }
    }
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.TakePicturePreview()) { bmp: Bitmap? ->
        bmp?.let { b -> take(ByteArrayOutputStream().also { b.compress(Bitmap.CompressFormat.JPEG, 92, it) }.toByteArray(), "", true) }
    }
    val file = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        uri?.let { takeFile(it, named = true) }
    }

    ModalBottomSheet(onDismissRequest = onDismiss, containerColor = t.bgBase) {
        Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 16.dp)) {
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.stamps_title), style = MaterialTheme.typography.titleLarge, color = t.text, modifier = Modifier.weight(1f))
                TextButton(onClick = { newFrom = true }) {
                    Icon(painterResource(R.drawable.ic_r_add), null, Modifier.size(20.dp))
                    Spacer(Modifier.width(6.dp))
                    Text(stringResource(R.string.stamps_new))
                }
            }
            problem?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = t.textMuted, modifier = Modifier.padding(vertical = 4.dp)) }
            val grid = rememberLazyGridState()
            LazyVerticalGrid(GridCells.Fixed(2), state = grid, horizontalArrangement = Arrangement.spacedBy(10.dp), verticalArrangement = Arrangement.spacedBy(10.dp), modifier = Modifier.heightIn(max = 560.dp).scrollEdgeFade(grid)) {
                if (mineCount > 0) item(span = { GridItemSpan(2) }) { Heading(stringResource(R.string.stamps_mine)) }
                items(cells.take(mineCount), key = { "m" + it.key }) { c -> StampCell(model, c, version, onPick = { place(c.key) }, onLong = { deleting = c }) }
                item(span = { GridItemSpan(2) }) { Heading(stringResource(R.string.stamps_standard)) }
                items(cells.drop(mineCount), key = { "s" + it.key }) { c -> StampCell(model, c, version, onPick = { place(c.key) }, onLong = null) }
            }
        }
    }
    if (newFrom) {
        ModalBottomSheet(onDismissRequest = { newFrom = false }, containerColor = t.bgBase) {
            Column(Modifier.fillMaxWidth().weight(1f, fill = false).fadedVerticalScroll().padding(bottom = 16.dp)) {
                Text(stringResource(R.string.stamps_new_from), style = MaterialTheme.typography.titleMedium, color = t.text, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
                val row: @Composable (Int, Int, () -> Unit) -> Unit = { icon, label, f ->
                    DropdownMenuItem(text = { Text(stringResource(label)) }, leadingIcon = { Icon(painterResource(icon), null, Modifier.size(22.dp)) }, onClick = {
                        newFrom = false
                        f()
                    }, modifier = Modifier.padding(horizontal = 8.dp))
                }
                row(R.drawable.ic_r_image, R.string.stamps_photos) { photo.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
                if (context.packageManager.hasSystemFeature("android.hardware.camera.any")) row(R.drawable.ic_r_scan, R.string.stamps_camera) { camera.launch(null) }
                row(R.drawable.ic_m_source, R.string.stamps_files) { file.launch(FileNames.OPEN_PDF_MIME_TYPES) }
                row(R.drawable.ic_m_save_copy, R.string.stamps_paste) {
                    val clip = (context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).primaryClip
                    val uri = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.uri
                    if (uri == null) problem = noImage else takeFile(uri, named = false)
                }
                row(R.drawable.ic_r_text_box, R.string.stamps_text) { writing = true }
            }
        }
    }
    if (writing) {
        TextStampDialog(onDismiss = { writing = false }) { words, colour, border, label ->
            val l = lib ?: return@TextStampDialog
            if (l.addWords(label, words, colour, border) == 0) {
                writing = false
                l.mine().lastOrNull()?.let { place(it.id) }
            }
        }
    }
    deleting?.let { c ->
        AlertDialog(
            onDismissRequest = { deleting = null },
            title = { Text(c.label, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
            confirmButton = { TextButton(onClick = { lib?.remove(c.key); deleting = null; version++ }) { Text(stringResource(R.string.stamps_delete), color = t.danger) } },
            dismissButton = { TextButton(onClick = { deleting = null }) { Text(stringResource(R.string.cancel)) } },
        )
    }
}

@Composable
private fun Heading(text: String) {
    val t = LocalTokens.current
    Text(text, style = MaterialTheme.typography.labelLarge, color = t.textMuted, modifier = Modifier.padding(top = 8.dp, bottom = 2.dp))
}

/** A cell: the stamp drawn as placing will draw it, on paper; held, one's own offers Delete. */
@Composable
private fun StampCell(model: ReaderModel, c: Cell, version: Int, onPick: () -> Unit, onLong: (() -> Unit)?) {
    val context = LocalContext.current
    val t = LocalTokens.current
    val px = with(LocalDensity.current) { 30.dp.roundToPx() }
    val pic = remember(c.key, version) { Stamping.library(context)?.picture(c.key, model.stampFill(c.key), px, px * 8) }
    Box(
        Modifier.fillMaxWidth().height(56.dp).background(Color.White, RoundedCornerShape(10.dp)).border(1.dp, t.border, RoundedCornerShape(10.dp))
            .combinedClickable(role = Role.Button, onLongClick = onLong, onClick = onPick).semantics { contentDescription = c.label }.padding(horizontal = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        if (pic != null) Image(pic.asImageBitmap(), null, Modifier.height(30.dp)) else Text(c.label, color = Color.Black)
    }
}

/** A stamp of words: its fields filled in when placed, a colour, a frame; Save stamp keeps it and places it. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TextStampDialog(onDismiss: () -> Unit, onSave: (words: String, colour: FloatArray, border: Int, label: String) -> Unit) {
    val t = LocalTokens.current
    var words by remember { mutableStateOf("") }
    var label by remember { mutableStateOf("") }
    var colour by remember { mutableIntStateOf(0) }
    var border by remember { mutableIntStateOf(Native.STAMP_BORDER_BOX) }
    var problem by remember { mutableStateOf<String?>(null) }
    val need = stringResource(R.string.stamps_need_words)
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.stamps_new_title)) },
        text = {
            Column(Modifier.fadedVerticalScroll(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                OutlinedTextField(words, { words = it; problem = null }, label = { Text(stringResource(R.string.stamps_words)) }, placeholder = { Text(stringResource(R.string.stamps_words_empty)) }, isError = problem != null, supportingText = problem?.let { { FieldError(it) } }, maxLines = 4, modifier = Modifier.fillMaxWidth())
                FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(stringResource(R.string.stamps_add), Modifier.padding(vertical = 12.dp), color = t.textMuted)
                    for ((key, name) in listOf("date" to R.string.stamps_field_date, "name" to R.string.stamps_field_name, "page" to R.string.stamps_field_page)) {
                        TextButton(onClick = { words += (if (words.isEmpty() || words.endsWith(" ") || words.endsWith("\n")) "" else " ") + "{" + key + "}" }) { Text(stringResource(name)) }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Stamping.COLOURS.forEachIndexed { i, (rgb, name) ->
                        val desc = stringResource(name)
                        Box(
                            Modifier.size(36.dp).selectable(i == colour, role = Role.RadioButton) { colour = i }.semantics { contentDescription = desc },
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(Modifier.size(26.dp).background(Color(rgb[0], rgb[1], rgb[2]), CircleShape).then(if (i == colour) Modifier.border(2.dp, t.text, CircleShape) else Modifier))
                        }
                    }
                }
                val borders = listOf(Native.STAMP_BORDER_NONE to R.string.stamps_border_none, Native.STAMP_BORDER_BOX to R.string.stamps_border_box, Native.STAMP_BORDER_DOUBLE to R.string.stamps_border_double)
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                    borders.forEachIndexed { i, (b, name) ->
                        SegmentedButton(selected = border == b, onClick = { border = b }, shape = SegmentedButtonDefaults.itemShape(i, borders.size)) { Text(stringResource(name)) }
                    }
                }
                OutlinedTextField(label, { label = it }, label = { Text(stringResource(R.string.stamps_name)) }, singleLine = true, modifier = Modifier.fillMaxWidth())
            }
        },
        confirmButton = {
            TextButton(onClick = {
                val w = words.trim()
                if (w.isEmpty()) problem = need else onSave(w, Stamping.COLOURS[colour].first, border, label.trim())
            }) { Text(stringResource(R.string.stamps_save)) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } },
    )
}

/** Settings' Stamps: the name standard stamps carry, and one's stamps to and from one file. */
@Composable
internal fun StampsSettingsRows() {
    val context = LocalContext.current
    val t = LocalTokens.current
    val lib = remember { Stamping.library(context) }
    var name by remember { mutableStateOf(lib?.name ?: "") }
    var note by remember { mutableStateOf<String?>(null) }
    val res = LocalResources.current
    val scope = rememberCoroutineScope()
    // The file picked is another app's provider's: written and read off the main thread, a read bounded (Stamping.read).
    val export = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/json")) { uri ->
        val l = lib ?: return@rememberLauncherForActivityResult
        uri ?: return@rememberLauncherForActivityResult
        scope.launch {
            note = withContext(Dispatchers.IO) {
                val tmp = File(context.cacheDir, "stamps-export.json")
                val said = if (l.export(tmp) == 0) runCatching { context.contentResolver.openOutputStream(uri)?.use { o -> tmp.inputStream().use { it.copyTo(o) } }; null }.getOrElse { res.getString(R.string.stamps_cant_file, it.message ?: "") }
                else res.getString(R.string.stamps_cant_file, "")
                tmp.delete()
                said
            }
        }
    }
    val import = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        val l = lib ?: return@rememberLauncherForActivityResult
        uri ?: return@rememberLauncherForActivityResult
        scope.launch {
            note = withContext(Dispatchers.IO) {
                val tmp = File(context.cacheDir, "stamps-import.json")
                val n = Stamping.read(context, uri)?.let { bytes ->
                    tmp.writeBytes(bytes)
                    l.import(tmp)
                } ?: -1
                tmp.delete()
                if (n >= 0) res.getQuantityString(R.plurals.stamps_imported, n, n) else res.getString(R.string.stamps_cant_file, "")
            }
        }
    }
    Column(Modifier.fillMaxWidth().padding(start = 20.dp, end = 16.dp, top = 8.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(name, { name = it; lib?.name = it.trim() }, label = { Text(stringResource(R.string.your_name)) }, supportingText = { Text(stringResource(R.string.stamps_your_name_about)) }, singleLine = true, modifier = Modifier.fillMaxWidth())
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            NeutralButton(stringResource(R.string.stamps_export), onClick = { export.launch(res.getString(R.string.stamps_title) + ".json") })
            NeutralButton(stringResource(R.string.stamps_import), onClick = { import.launch(arrayOf("application/json", "application/octet-stream")) })
        }
        note?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = t.textMuted) }
    }
}
