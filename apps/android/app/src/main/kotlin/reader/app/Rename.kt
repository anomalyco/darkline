package reader.app

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.MediaStore
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import reader.app.ui.LocalTokens
import reader.engine.Formats
import java.io.File

/** A file's name as a person types it: what's wrong with it (said under the field), or null. */
internal object FileNames {
    /** Characters a file system or a provider may refuse in a name. */
    private const val BAD = "/\\:*?\"<>|"

    /**
     * Unicode bidi and zero-width format controls (Cf) that survive ISO-control checks and can
     * visually reorder a filename's apparent extension in file managers and share sheets (T10-001).
     */
    internal fun isBidiOrFormatControl(c: Char): Boolean =
        c == '\u061C' ||
            c in '\u200B'..'\u200F' ||
            c in '\u202A'..'\u202E' ||
            c in '\u2066'..'\u2069' ||
            c == '\uFEFF'

    /**
     * Strips ISO control characters, path separators, and Unicode bidi/format controls from a
     * document-derived suggested file name so saved/exported copies cannot spoof extensions
     * (T10-001). Falls back to [fallback] if nothing usable remains.
     */
    fun sanitizeSuggested(name: String?, fallback: String): String {
        val clean = name.orEmpty()
            .filterNot { it.code < 32 || it.code == 127 || it == '/' || it == '\\' || isBidiOrFormatControl(it) }
            .trim()
        return if (clean.isEmpty() || clean == "." || clean == "..") fallback else clean
    }

    fun problem(context: Context, name: String): String? {
        val n = name.trim()
        if (n.isEmpty() || n == "." || n == "..") return context.getString(R.string.name_empty)
        // T10-001: reject bidi/zero-width format controls alongside Cc and reserved punctuation.
        val bad = n.filter { it in BAD || it.code < 32 || it.code == 127 || isBidiOrFormatControl(it) }.toSet()
        if (bad.isNotEmpty()) return context.getString(R.string.name_characters, bad.joinToString(" ") { if (it.code < 32 || it.code == 127 || isBidiOrFormatControl(it)) "␀" else it.toString() })
        return null
    }

    /** [name] with ".pdf" after it, unless it has it; strips bidi/format controls (T10-001). */
    fun pdf(name: String) = name
        .filterNot(::isBidiOrFormatControl)
        .trim()
        .let { if (it.endsWith(".pdf", ignoreCase = true)) it else "$it.pdf" }

    /** [name] without ".pdf": what the field shows, all of it selected. */
    fun base(name: String) = name.removeSuffix(".pdf").removeSuffix(".PDF")

    // MIME filter for PDF document pickers: Android's DocumentsProvider assigns extensionless PDFs
    // application/octet-stream or generic MIME types, so arrayOf("application/pdf") greys them out.
    // Allowing all MIME types keeps extensionless PDFs selectable; the engine validates %PDF-
    // structure on open and surfaces R.string.error_invalid for non-PDFs.
    val OPEN_PDF_MIME_TYPES = arrayOf("*/*")

    // MIME filter for opening documents: every enabled built-in format's MIME types, then */* so
    // files a provider gives a generic type or none (extensionless PDFs, cloud-backed EPUBs) stay
    // selectable. The core says whether a picked file is a supported format.
    fun openDocumentMimeTypes(): Array<String> {
        val mimes = Formats.enabledMimeTypes().toMutableList()
        if ("*/*" !in mimes) mimes += "*/*"
        return mimes.toTypedArray()
    }

    private val PDF_MAGIC = byteArrayOf('%'.code.toByte(), 'P'.code.toByte(), 'D'.code.toByte(), 'F'.code.toByte(), '-'.code.toByte())
    private const val PDF_HEADER_SNIFF_LEN = 1024

    /** Whether [bytes] carries a `%PDF-` header within its first 1024 bytes (ISO 32000-1). */
    fun hasPdfHeader(bytes: ByteArray, length: Int = bytes.size): Boolean {
        val limit = minOf(length, bytes.size, PDF_HEADER_SNIFF_LEN)
        if (limit < PDF_MAGIC.size) return false
        outer@ for (i in 0..(limit - PDF_MAGIC.size)) {
            for (j in PDF_MAGIC.indices) {
                if (bytes[i + j] != PDF_MAGIC[j]) continue@outer
            }
            return true
        }
        return false
    }

    /** Sniff up to the first 1024 bytes of [uri] via [resolver] for a `%PDF-` header. */
    fun hasPdfHeader(resolver: android.content.ContentResolver, uri: Uri): Boolean = runCatching {
        resolver.openInputStream(uri)?.use { input ->
            val buf = ByteArray(PDF_HEADER_SNIFF_LEN)
            var total = 0
            while (total < buf.size) {
                val n = input.read(buf, total, buf.size - total)
                if (n <= 0) break
                total += n
            }
            hasPdfHeader(buf, total)
        } == true
    }.getOrDefault(false)
}

/** What renaming a file came to. */
internal sealed interface Renamed {
    /** Done: the file's URI now (a provider may give it a new one) and its name. */
    class Done(val uri: Uri, val name: String) : Renamed

    /** A file of that name is there already. */
    data object Taken : Renamed

    /** It can't be renamed where it is (another app's file shared for reading, or a provider that doesn't rename). */
    data object Cant : Renamed
}

/**
 * Renames the file behind [uri] to [name] (".pdf" added) where it is, off the main thread: the app's own scans
 * (a file in its Scans folder, or in Documents through MediaStore), or a document whose provider renames
 * (DocumentsContract, its grant passed to the new URI). Anything else can't be.
 */
internal fun renameFile(context: Context, uri: Uri, name: String): Renamed {
    val to = FileNames.pdf(name)
    val r = context.contentResolver
    return runCatching {
        when {
            uri.authority == context.packageName + SCANS_AUTHORITY -> {
                // The Scans folder's files ("scans/<name>"); the sample and the rest of what the provider shares stay as they are.
                val segs = uri.pathSegments
                if (segs.size != 2 || segs[0] != "scans") return Renamed.Cant
                val dir = File(context.filesDir, SCANS)
                val from = File(dir, segs[1])
                val target = File(dir, to)
                if (target.exists() && target.canonicalPath != from.canonicalPath) return Renamed.Taken
                if (!from.renameTo(target)) return Renamed.Cant
                Renamed.Done(FileProvider.getUriForFile(context, context.packageName + SCANS_AUTHORITY, target), to)
            }
            uri.authority == MediaStore.AUTHORITY -> {
                // Only the app's own (its scans in Documents): another app's isn't ours to rename.
                if (Scans.find(context, to)?.let { it != uri } == true) return Renamed.Taken
                if (r.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.DISPLAY_NAME, to) }, null, null) < 1) return Renamed.Cant
                Renamed.Done(uri, Scans.nameOf(context, uri) ?: to)
            }
            DocumentsContract.isDocumentUri(context, uri) -> {
                val flags = r.query(uri, arrayOf(DocumentsContract.Document.COLUMN_FLAGS), null, null, null)?.use { c -> if (c.moveToFirst()) c.getInt(0) else 0 } ?: 0
                if (flags and DocumentsContract.Document.FLAG_SUPPORTS_RENAME == 0) return Renamed.Cant
                val now = DocumentsContract.renameDocument(r, uri, to) ?: uri
                if (now != uri) runCatching { r.takePersistableUriPermission(now, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION) }
                // The provider's name for it (one may add " (1)" rather than refuse a name that's taken).
                val shown = r.query(now, arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME), null, null, null)?.use { c -> if (c.moveToFirst()) c.getString(0) else null } ?: to
                Renamed.Done(now, shown)
            }
            else -> Renamed.Cant
        }
    }.getOrElse { Renamed.Cant }
}

/**
 * A file's name to type: [initial] in the field with its name before ".pdf" selected (typing replaces it),
 * [confirm] the button's word. What's wrong with a name is said under the field ([check], then [error] from
 * the caller, such as a name that's taken) until it changes; the dialog stays.
 */
@Composable
internal fun NameDialog(title: String, initial: String, confirm: String, error: String?, onDismiss: () -> Unit, onDone: (String) -> Unit) {
    val t = LocalTokens.current
    val context = androidx.compose.ui.platform.LocalContext.current
    val base = FileNames.base(initial)
    var value by remember { mutableStateOf(TextFieldValue(base, TextRange(0, base.length))) }
    var shown by remember(error) { mutableStateOf(error) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    val done = {
        val problem = FileNames.problem(context, value.text)
        if (problem != null) shown = problem else onDone(value.text.trim())
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        title = { Text(title, color = t.text) },
        text = {
            Column {
                OutlinedTextField(
                    value = value,
                    onValueChange = {
                        if (it.text != value.text) shown = null
                        value = it
                    },
                    modifier = Modifier.fillMaxWidth().focusRequester(focus),
                    label = { Text(stringResource(R.string.file_name)) },
                    suffix = { Text(".pdf", color = t.textMuted) },
                    singleLine = true,
                    isError = shown != null,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { done() }),
                )
                shown?.let {
                    Spacer(Modifier.height(8.dp))
                    FieldError(it)
                }
            }
        },
        confirmButton = { TextButton(onClick = done, shape = MaterialTheme.shapes.small) { Text(confirm) } },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}

/**
 * A file that can't be renamed where it is: saying so, and the choice, Save a copy (a new name in the picker) or Cancel.
 * Where no copy can be made there's nothing to choose: the error pill says it instead.
 */
@Composable
internal fun CantRenameDialog(onCopy: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = t.bgBase,
        title = { Text(stringResource(R.string.cant_rename), color = t.text) },
        text = { Text(stringResource(R.string.cant_rename_about), color = t.textMuted) },
        confirmButton = { TextButton(onClick = onCopy, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.save_copy)) } },
        dismissButton = { TextButton(onClick = onDismiss, shape = MaterialTheme.shapes.small) { Text(stringResource(R.string.cancel)) } },
    )
}
