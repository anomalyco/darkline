package reader.app

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Resources
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Build
import android.util.LruCache
import android.view.ViewGroup
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.content.FileProvider
import androidx.core.graphics.createBitmap
import androidx.core.view.WindowCompat
import java.io.File
import java.util.Locale
import kotlin.coroutines.cancellation.CancellationException
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.DarkTokens
import reader.app.ui.LocalTokens
import reader.engine.Cancel
import reader.engine.Document
import reader.engine.Figure
import reader.engine.figureImage
import reader.engine.figures
import reader.ffi.Native

/**
 * Reading mode's image viewer (the desktop's reading-images, the lightbox Apple Books, Kindle and the Wikipedia app share):
 * the whole window, the picture fitted on a near-black ground whatever the theme, "Image 3 of 17 · page 5" and its caption
 * over it; every figure of the document a swipe away in reading order (mirrored right to left), never wrapping round; a
 * pinch, a double tap between fit and 2×, a drag to pan a zoomed one; Show on page, Copy image and Save image… (the share
 * sheet). Closed by its button, a swipe down or Back (which fits a zoomed picture first). It opens and closes in one frame.
 */
@Composable
internal fun ImageViewer(doc: Document, opened: FlowView.Opened, name: String, onShowPage: (Int, Float) -> Unit, onClose: () -> Unit) {
    val context = LocalContext.current
    // The document's figures, once flowed: until then the one opened, alone.
    var figures by remember { mutableStateOf<List<Figure>?>(null) }
    LaunchedEffect(doc) {
        val cancel = Cancel()
        try {
            figures = withContext(Dispatchers.IO) { doc.figures(cancel) }
        } catch (e: CancellationException) {
            cancel.cancel()
            throw e
        } finally {
            cancel.close()
        }
    }
    val one = remember(opened) { Figure(opened.page, opened.x0, opened.y0, opened.x1, opened.y1, "Figure", null) }
    val list = figures
    val start = list?.indexOfFirst { it.at(opened.page, opened.x0, opened.y0, opened.x1, opened.y1) }?.takeIf { it >= 0 }
    val shown = if (list != null && start != null) list else listOf(one)
    // The pictures drawn, the last few kept (and kept when the pager's made again once the list comes: nothing blinks).
    val drawn = remember { LruCache<String, ImageBitmap>(8) }
    Dialog(onDismissRequest = onClose, properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        val view = LocalView.current
        SideEffect {
            (view.parent as? DialogWindowProvider)?.window?.let { w ->
                // The whole window, nothing dimmed or faded in or out (DESIGN.md), light icons over the dark ground.
                w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
                w.setWindowAnimations(0)
                w.setDimAmount(0f)
                WindowCompat.getInsetsController(w, w.decorView).run {
                    isAppearanceLightStatusBars = false
                    isAppearanceLightNavigationBars = false
                }
            }
        }
        CompositionLocalProvider(LocalTokens provides DarkTokens) {
            // A new pager once the list is known, at the figure opened (the same picture: nothing moves).
            key(shown.size) { Viewer(doc, shown, start ?: 0, opened.rtl, list != null && start != null, name, context, drawn, onShowPage, onClose) }
        }
    }
}

@Composable
private fun Viewer(doc: Document, shown: List<Figure>, start: Int, rtl: Boolean, known: Boolean, name: String, context: Context, drawn: LruCache<String, ImageBitmap>, onShowPage: (Int, Float) -> Unit, onClose: () -> Unit) {
    val t = LocalTokens.current
    val scope = rememberCoroutineScope()
    val pager = rememberPagerState(initialPage = start) { shown.size }
    val i = pager.currentPage
    val f = shown[i]
    var zoom by remember { mutableFloatStateOf(1f) }
    var pan by remember { mutableStateOf(Offset.Zero) }
    var box by remember { mutableStateOf(IntSize.Zero) }
    var drop by remember { mutableFloatStateOf(0f) }
    var note by remember { mutableStateOf<String?>(null) }
    // Copy or Save image that couldn't make the picture's file: the error pill, until it's closed, or the picture changes,
    // and what Try again does (the same again).
    var failedAgain by remember { mutableStateOf<(() -> Unit)?>(null) }
    LaunchedEffect(i) {
        zoom = 1f
        pan = Offset.Zero
        note = null
        failedAgain = null
    }
    val fit = {
        zoom = 1f
        pan = Offset.Zero
    }
    BackHandler(enabled = zoom > 1f, onBack = fit)
    // A zoomed picture pans within itself.
    fun clamp(o: Offset): Offset {
        val mx = box.width * (zoom - 1f) / 2f
        val my = box.height * (zoom - 1f) / 2f
        return Offset(o.x.coerceIn(-mx, mx), o.y.coerceIn(-my, my))
    }
    // Its digits, as the iPhone's: the numbering system the person chose (a -u-nu- in the app's or
    // the system's locale preferences, Android 14's regional preferences), else CLDR's default for
    // the language, Latin (Arabic's too, since CLDR 46, which Android 15 and older don't follow).
    val locale = LocalConfiguration.current.locales[0]
    val digits = remember(locale) {
        val chosen = locale.getUnicodeLocaleType("nu") ?: Resources.getSystem().configuration.locales[0].getUnicodeLocaleType("nu")
        Locale.Builder().setLocale(locale).setUnicodeLocaleKeyword("nu", chosen ?: "latn").build()
    }
    val title = if (known) String.format(digits, stringResource(R.string.image_position), String.format(digits, "%d", i + 1), shown.size, f.page + 1) else String.format(digits, stringResource(R.string.page), f.page + 1)
    val described = f.caption ?: f.alt.takeIf { it.isNotBlank() && it != "Figure" }
    val next = stringResource(R.string.image_next)
    val previous = stringResource(R.string.image_previous)
    val copied = stringResource(R.string.image_copied)
    val failed = stringResource(R.string.image_save_failed)
    val dropLimit = with(LocalDensity.current) { 120.dp.toPx() }
    Box(Modifier.fillMaxSize().background(t.surround).semantics { paneTitle = listOfNotNull(title, described).joinToString(", ") }) {
        HorizontalPager(
            pager,
            Modifier.fillMaxSize().offset { IntOffset(0, drop.roundToInt()) }
                // Down to close (when not zoomed): it follows the finger, and closes past its threshold.
                .pointerInput(zoom == 1f) {
                    if (zoom == 1f) detectVerticalDragGestures(
                        onDragEnd = { if (drop > dropLimit) onClose() else drop = 0f },
                        onDragCancel = { drop = 0f },
                    ) { c, dy ->
                        drop = max(0f, drop + dy)
                        c.consume()
                    }
                },
            reverseLayout = rtl,
            userScrollEnabled = zoom == 1f,
            beyondViewportPageCount = 1,
        ) { k ->
            val active = k == i
            Box(Modifier.fillMaxSize().padding(vertical = 96.dp), contentAlignment = Alignment.Center) {
                val g = shown[k]
                Picture(
                    doc, g, drawn,
                    Modifier.aspectRatio(max(g.width, 1f) / max(g.height, 1f))
                        .onSizeChanged { if (active) box = it }
                        .graphicsLayer {
                            if (active) {
                                scaleX = zoom
                                scaleY = zoom
                                translationX = pan.x
                                translationY = pan.y
                            }
                        }
                        .pointerInput(g) { detectTapGestures(onDoubleTap = { p -> if (zoom > 1f) fit() else { zoom = 2f; pan = clamp(Offset(size.width / 2f - p.x, size.height / 2f - p.y) * 2f) } }) }
                        // Two fingers zoom; one pans once zoomed (else the pager and the swipe down have it).
                        .pointerInput(g) {
                            awaitEachGesture {
                                awaitFirstDown(requireUnconsumed = false)
                                do {
                                    val e = awaitPointerEvent()
                                    if (e.changes.size > 1 || zoom > 1f) {
                                        zoom = (zoom * e.calculateZoom()).coerceIn(1f, 6f)
                                        pan = clamp(pan + e.calculatePan())
                                        e.changes.forEach { if (it.positionChanged()) it.consume() }
                                    }
                                } while (e.changes.any { it.pressed })
                            }
                        }
                        .semantics {
                            described?.let { contentDescription = it }
                            customActions = listOfNotNull(
                                (k + 1).takeIf { it < shown.size }?.let { n -> CustomAccessibilityAction(next) { scope.launch { pager.scrollToPage(n) }; true } },
                                (k - 1).takeIf { it >= 0 }?.let { n -> CustomAccessibilityAction(previous) { scope.launch { pager.scrollToPage(n) }; true } },
                            )
                        },
                )
            }
        }
        // Over it: Close, its place and caption; under it: what it can do.
        Column(Modifier.fillMaxWidth().statusBarsPadding().padding(start = 4.dp, end = 16.dp, top = 4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                BarIcon(R.drawable.ic_r_close, stringResource(R.string.close), onClick = onClose)
                Column(Modifier.weight(1f).padding(start = 4.dp)) {
                    Text(title, color = t.text, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    f.caption?.let { Text(it, color = t.textMuted, style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis) }
                }
            }
        }
        Column(Modifier.align(Alignment.BottomCenter).fillMaxWidth().navigationBarsPadding().padding(horizontal = 8.dp, vertical = 8.dp), horizontalAlignment = Alignment.CenterHorizontally) {
            failedAgain?.let { again ->
                ErrorPill(failed, stringResource(R.string.try_again), onFix = {
                    failedAgain = null
                    again()
                }, onClose = { failedAgain = null }, modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp))
            }
            note?.let { Text(it, color = t.text, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(bottom = 4.dp)) }
            fun copy() {
                note = null
                failedAgain = null
                scope.launch {
                    val file = withContext(Dispatchers.IO) { shareable(context, doc, f, i + 1, name) }
                    if (file == null) {
                        failedAgain = ::copy
                        return@launch
                    }
                    val clip = context.getSystemService(ClipboardManager::class.java)
                    clip.setPrimaryClip(ClipData.newUri(context.contentResolver, file.first.name, uri(context, file.first)))
                    // Android 13 and later say so themselves.
                    if (Build.VERSION.SDK_INT < 33) {
                        note = copied
                        delay(2000)
                        if (note == copied) note = null
                    }
                }
            }
            fun save() {
                note = null
                failedAgain = null
                scope.launch {
                    val file = withContext(Dispatchers.IO) { shareable(context, doc, f, i + 1, name) }
                    if (file == null) {
                        failedAgain = ::save
                        return@launch
                    }
                    val u = uri(context, file.first)
                    val send = Intent(Intent.ACTION_SEND).setType(file.second).putExtra(Intent.EXTRA_STREAM, u).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    send.clipData = ClipData.newRawUri(file.first.name, u)
                    runCatching { context.startActivity(Intent.createChooser(send, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }.onFailure { failedAgain = ::save }
                }
            }
            // A label never broken (German's "Bild sichern …" left its "…" alone on a line): a button that doesn't fit goes
            // whole to a second line.
            FlowRow(Modifier.heightIn(min = 48.dp), horizontalArrangement = Arrangement.Center) {
                TextButton(onClick = { onShowPage(f.page, f.y0) }) { Text(stringResource(R.string.show_on_page), color = t.text, maxLines = 1, softWrap = false) }
                TextButton(onClick = ::copy) { Text(stringResource(R.string.image_copy), color = t.text, maxLines = 1, softWrap = false) }
                TextButton(onClick = ::save) { Text(stringResource(R.string.image_save), color = t.text, maxLines = 1, softWrap = false) }
            }
        }
    }
}

/** A figure's picture, fitted: its own image when it's one (and Android reads its kind), else its region drawn at twice the fitted size. */
@Composable
private fun Picture(doc: Document, f: Figure, drawn: LruCache<String, ImageBitmap>, modifier: Modifier) {
    val t = LocalTokens.current
    val window = LocalWindowInfo.current.containerSize
    val key = "${f.page}:${f.x0}:${f.y0}:${f.x1}:${f.y1}"
    var bmp by remember(f) { mutableStateOf<ImageBitmap?>(drawn.get(key)) }
    LaunchedEffect(f) {
        if (bmp != null) return@LaunchedEffect
        val cancel = Cancel()
        try {
            bmp = withContext(Dispatchers.IO) { picture(doc, f, window.width, window.height, cancel) }?.asImageBitmap()?.also { drawn.put(key, it) }
        } catch (e: CancellationException) {
            cancel.cancel()
            throw e
        } finally {
            cancel.close()
        }
    }
    // Its place kept from its shape before its pixels, on white paper (as iOS's, and the flow's figures): a transparent
    // diagram's black lines and words were lost on the dark ground.
    Box(modifier.background(Color.White)) {
        bmp?.let { Image(it, null, Modifier.fillMaxSize(), contentScale = ContentScale.Fit) }
    }
}

/** The picture at about twice [w] by [h] (the window's): the image's own pixels, read smaller when much bigger, else the region drawn. */
private fun picture(doc: Document, f: Figure, w: Int, h: Int, cancel: Cancel): Bitmap? {
    val most = 2 * max(w, h)
    doc.figureImage(f, cancel)?.let { (bytes, format) ->
        // JPEG 2000 isn't Android's to read: drawn from the page instead.
        if (format != Native.IMAGE_JP2) {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            var sample = 1
            while (max(bounds.outWidth, bounds.outHeight) / (sample * 2) >= most) sample *= 2
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })?.let { return it }
        }
    }
    val fitted = min(w / max(f.width, 1f), h / max(f.height, 1f))
    return region(doc, f, min(2f * fitted, 4096f / max(max(f.width, f.height), 1f)), 4096, cancel)
}

/** Figure [f]'s region drawn from its page at [scale] pixels a point, capped at [maxSide] pixels. */
private fun region(doc: Document, f: Figure, initialScale: Float, maxSide: Int, cancel: Cancel): Bitmap? {
    if (!initialScale.isFinite() || initialScale <= 0f ||
        !f.x0.isFinite() || !f.y0.isFinite() || !f.x1.isFinite() || !f.y1.isFinite() ||
        f.x1 <= f.x0 || f.y1 <= f.y0 || f.x1 <= 0f || f.y1 <= 0f
    ) return null
    var scale = initialScale
    var x = 0
    var y = 0
    var pw = 0
    var ph = 0
    while (true) {
        x = floor(f.x0 * scale).toInt().coerceAtLeast(0)
        y = floor(f.y0 * scale).toInt().coerceAtLeast(0)
        if (x >= Int.MAX_VALUE || y >= Int.MAX_VALUE) return null
        pw = max(1, ceil(f.x1 * scale).toInt() - x)
        ph = max(1, ceil(f.y1 * scale).toInt() - y)
        val side = max(pw, ph)
        if (side <= maxSide) break
        val next = scale * (maxSide - 1f) / side
        if (!(next > 0f && next < scale)) break
        scale = next
    }
    val bmp = runCatching { createBitmap(pw, ph) }.getOrNull() ?: return null
    bmp.eraseColor(android.graphics.Color.WHITE)
    val ok = runCatching { doc.renderInto(f.page, scale, x, y, pw, ph, bmp, cancel) }.getOrDefault(-1) == 0
    return if (ok) bmp else null.also { bmp.recycle() }
}

/**
 * Figure [f] as a file to share or copy, "<document> image <n>" in the cache's images: the image's own bytes in its own
 * kind when it's one (a JPEG, JPEG 2000 or PNG), else a PNG of its region at 300 dpi (its longer side at most 8,192
 * pixels). With its type; null when it couldn't be made.
 */
private fun shareable(context: Context, doc: Document, f: Figure, n: Int, name: String): Pair<File, String>? {
    val dir = File(context.cacheDir, "images")
    dir.mkdirs()
    dir.listFiles()?.forEach { it.delete() }
    val safeName = FileNames.sanitizeSuggested(name, context.getString(R.string.document))
    val base = context.getString(R.string.image_file_name, safeName.substringBeforeLast('.').ifBlank { safeName }, n.toString()).replace('/', '-')
    val cancel = Cancel()
    return try {
        doc.figureImage(f, cancel)?.let { (bytes, format) ->
            val (ext, type) = when (format) {
                Native.IMAGE_JPEG -> "jpg" to "image/jpeg"
                Native.IMAGE_JP2 -> "jp2" to "image/jp2"
                else -> "png" to "image/png"
            }
            File(dir, "$base.$ext").takeIf { runCatching { it.writeBytes(bytes) }.isSuccess }?.let { it to type }
        } ?: run {
            val bmp = region(doc, f, min(300f / 72f, 8192f / max(max(f.width, f.height), 1f)), 8192, cancel) ?: return null
            val file = File(dir, "$base.png")
            val ok = runCatching { file.outputStream().use { bmp.compress(Bitmap.CompressFormat.PNG, 100, it) } }.getOrDefault(false)
            bmp.recycle()
            if (ok) file to "image/png" else null
        }
    } finally {
        cancel.close()
    }
}

private fun uri(context: Context, file: File) = FileProvider.getUriForFile(context, context.packageName + SCANS_AUTHORITY, file)
