package reader.app

import android.content.ContentUris
import android.content.Context
import android.content.Intent
import android.database.ContentObserver
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.Settings
import android.text.format.DateUtils
import android.text.format.Formatter
import android.util.Log
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import androidx.lifecycle.compose.LifecycleResumeEffect
import java.io.File
import java.text.Collator
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import reader.app.ui.LocalTokens
import reader.app.ui.Menu
import reader.app.ui.NeutralButton
import reader.app.ui.tabularDigits

/** A PDF on the device: where the reader opens it, its name, its folder, size and when it changed. */
internal data class Pdf(val uri: Uri, val name: String, val folder: String, val size: Long, val modified: Long)

/**
 * Every PDF on the device, for Home's All PDFs: with All files access the system's index (MediaStore: PDFs by
 * type, or by name for files it doesn't know the type of), no crawl; without it the folders the person picked
 * (crawled once, kept) and the app's own scans. The last list is kept (in memory and on disk) to show at once.
 */
internal object AllPdfs {
    private const val TAG = "allpdfs"
    @Volatile private var last: List<Pdf>? = null

    /** Whether every PDF may be listed: All files access (Android 11 and later; Android 10 has none, only picked folders). */
    fun granted() = canListAll && Environment.isExternalStorageManager()

    val canListAll get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R

    private fun prefs(context: Context) = context.getSharedPreferences("all-pdfs", Context.MODE_PRIVATE)

    /** The folders picked (their trees), in the order they were. */
    fun folders(context: Context): List<Uri> = prefs(context).getString("folders", null)?.let { s -> JSONArray(s).let { a -> List(a.length()) { Uri.parse(a.getString(it)) } } }.orEmpty()

    fun addFolder(context: Context, tree: Uri) = setFolders(context, (folders(context) - tree) + tree)

    /** [tree] no longer listed, and the app's access to it given back. */
    fun removeFolder(context: Context, tree: Uri) {
        setFolders(context, folders(context) - tree)
        runCatching { context.contentResolver.releasePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
    }

    private fun setFolders(context: Context, l: List<Uri>) = prefs(context).edit { putString("folders", JSONArray(l.map { it.toString() }).toString()) }

    /** A folder as it's named in the list of them: its path on its storage ("Download/many"). */
    fun folderName(tree: Uri): String = runCatching { DocumentsContract.getTreeDocumentId(tree).substringAfter(':').ifEmpty { tree.lastPathSegment } }.getOrNull() ?: tree.toString()

    /** The list as it was last time (this run's, else the one kept on disk), or null. Off the main thread for the disk. */
    fun cached(context: Context): List<Pdf>? = last ?: runCatching { read(File(context.cacheDir, "all-pdfs.json")) }.getOrNull()?.also { last = it }

    /** The list now, kept for next time. Off the main thread. */
    fun list(context: Context): List<Pdf> {
        val t = SystemClock.elapsedRealtime()
        val all = if (granted()) indexed(context) else picked(context) + Scans.list(context).map { Pdf(it.uri, it.name, Scans.folder(context).trimEnd('/'), -1, it.modified) }
        // Kept again only when it changed.
        val changed = all != last
        last = all
        Log.i(TAG, "listed " + all.size + " in " + (SystemClock.elapsedRealtime() - t) + " ms" + if (changed) "" else ", unchanged")
        if (changed) runCatching { write(File(context.cacheDir, "all-pdfs.json"), all) }
        return all
    }

    /** MediaStore's PDFs, only the columns shown. */
    private fun indexed(context: Context): List<Pdf> {
        val files = MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL)
        val cols = arrayOf(MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_MODIFIED)
        val where = MediaStore.MediaColumns.MIME_TYPE + " = ? OR " + MediaStore.MediaColumns.DISPLAY_NAME + " LIKE ?"
        return context.contentResolver.query(files, cols, where, arrayOf("application/pdf", "%.pdf"), null)?.use { c ->
            ArrayList<Pdf>(c.count).apply {
                while (c.moveToNext()) add(Pdf(ContentUris.withAppendedId(files, c.getLong(0)), c.getString(1) ?: continue, c.getString(2)?.trimEnd('/').orEmpty(), c.getLong(3), c.getLong(4) * 1000))
            }
        }.orEmpty()
    }

    /** A picked folder as last read this run: its PDFs, each folder's date in it (its id's), and when it was read. */
    private class Read(val pdfs: List<Pdf>, val dates: Map<String, Long>, val at: Long)
    private val read = HashMap<Uri, Read>()

    /**
     * The picked folders' PDFs, their subfolders too, each folder read again only when it changed: on the device's
     * own storage (ExternalStorageProvider, which dates a folder as its files come and go) first only its folders'
     * dates (a row each); any other provider's (whose dates may not follow), read again whole at most once a minute.
     */
    private fun picked(context: Context): List<Pdf> = folders(context).flatMap { tree ->
        val was = synchronized(read) { read[tree] }
        val now = SystemClock.elapsedRealtime()
        val same = was != null && if (tree.authority == DATED && was.dates.values.all { it > 0 }) dated(context, tree, was.dates) else now - was.at < UNDATED
        if (same) was.pdfs else crawl(context, tree).also { synchronized(read) { read[tree] = it } }.pdfs
    }

    /** Whether each of [dates]' folders still has its date (one row each, no listing). */
    private fun dated(context: Context, tree: Uri, dates: Map<String, Long>): Boolean = dates.all { (id, date) ->
        runCatching {
            context.contentResolver.query(DocumentsContract.buildDocumentUriUsingTree(tree, id), arrayOf(DocumentsContract.Document.COLUMN_LAST_MODIFIED), null, null, null)?.use { c -> c.moveToFirst() && c.getLong(0) == date }
        }.getOrNull() == true
    }

    private fun crawl(context: Context, tree: Uri): Read {
        val r = context.contentResolver
        val out = ArrayList<Pdf>()
        val dates = HashMap<String, Long>()
        val root = DocumentsContract.getTreeDocumentId(tree)
        val name = r.query(DocumentsContract.buildDocumentUriUsingTree(tree, root), arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME, DocumentsContract.Document.COLUMN_LAST_MODIFIED), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0).also { dates[root] = c.getLong(1) } else null
        } ?: ""
        val cols = arrayOf(DocumentsContract.Document.COLUMN_DOCUMENT_ID, DocumentsContract.Document.COLUMN_DISPLAY_NAME, DocumentsContract.Document.COLUMN_MIME_TYPE, DocumentsContract.Document.COLUMN_SIZE, DocumentsContract.Document.COLUMN_LAST_MODIFIED)
        val queue = ArrayDeque(listOf(root to name))
        while (queue.isNotEmpty() && out.size < MAX_CRAWL) {
            val (dir, path) = queue.removeFirst()
            runCatching {
                r.query(DocumentsContract.buildChildDocumentsUriUsingTree(tree, dir), cols, null, null, null)?.use { c ->
                    while (c.moveToNext()) {
                        val id = c.getString(0)
                        val n = c.getString(1) ?: continue
                        val mime = c.getString(2)
                        if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
                            queue.add(id to "$path/$n")
                            dates[id] = c.getLong(4)
                        }
                        else {
                            val docUri = DocumentsContract.buildDocumentUriUsingTree(tree, id)
                            if (mime == "application/pdf" || n.endsWith(".pdf", ignoreCase = true) || (!n.contains('.') && FileNames.hasPdfHeader(r, docUri))) {
                                out += Pdf(docUri, n, path, c.getLong(3), c.getLong(4))
                            }
                        }
                    }
                }
            }
        }
        return Read(out, dates, SystemClock.elapsedRealtime())
    }

    private fun write(f: File, l: List<Pdf>) {
        val a = JSONArray()
        for (p in l) a.put(JSONObject().put("u", p.uri.toString()).put("n", p.name).put("f", p.folder).put("s", p.size).put("m", p.modified))
        val tmp = File(f.path + ".part")
        tmp.writeText(a.toString())
        tmp.renameTo(f)
    }

    private fun read(f: File): List<Pdf>? {
        if (!f.exists()) return null
        val a = JSONArray(f.readText())
        return List(a.length()) { i -> a.getJSONObject(i).let { o -> Pdf(Uri.parse(o.getString("u")), o.getString("n"), o.getString("f"), o.getLong("s"), o.getLong("m")) } }
    }

    /** How the list is sorted, remembered. */
    enum class Sort { NAME, DATE, SIZE, FOLDER }

    fun sort(context: Context) = runCatching { Sort.valueOf(prefs(context).getString("sort", null) ?: "DATE") }.getOrDefault(Sort.DATE)
    fun descending(context: Context) = prefs(context).getBoolean("descending", true)
    fun setSort(context: Context, s: Sort, descending: Boolean) = prefs(context).edit { putString("sort", s.name); putBoolean("descending", descending) }

    /** How often a folder whose provider isn't known to date its folders may be read again whole. */
    private const val UNDATED = 60_000L

    /** The provider known to date a folder as its files come and go: the device's own storage. */
    private const val DATED = "com.android.externalstorage.documents"

    /** A crawl stops at this many PDFs (a folder of a whole drive). */
    private const val MAX_CRAWL = 20_000
}

/**
 * Home's All PDFs: until the app may list them (nothing asked before this tab opens), a sentence and two buttons,
 * List all PDFs (the system's All files access) and Add folder (one folder, kept). Then the PDFs: a search box
 * filtering by name as it's typed, Sort (name, date modified, size, folder; up or down, remembered), each row as a
 * recent's (its folder, date and size), opening as one does. While it shows, the system's index is watched
 * (refreshed a second after it changes); it's read again as it shows and as the app comes back.
 */
@Composable
internal fun AllPdfsTab(bottom: Dp, query: String, hidden: Uri?, onOpen: (Uri) -> Unit) {
    val t = LocalTokens.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var granted by remember { mutableStateOf(AllPdfs.granted()) }
    var folders by remember { mutableStateOf<List<Uri>>(emptyList()) }
    var pdfs by remember { mutableStateOf<List<Pdf>?>(null) }
    var sort by remember { mutableStateOf(AllPdfs.sort(context)) }
    var descending by remember { mutableStateOf(AllPdfs.descending(context)) }
    var job by remember { mutableStateOf<Job?>(null) }
    val refresh = {
        job?.cancel()
        job = scope.launch {
            val g = AllPdfs.granted()
            val f = withContext(Dispatchers.IO) { AllPdfs.folders(context) }
            granted = g
            folders = f
            if (g || f.isNotEmpty()) {
                if (pdfs == null) pdfs = withContext(Dispatchers.IO) { AllPdfs.cached(context) }
                val now = withContext(Dispatchers.IO) { AllPdfs.list(context) }
                if (now != pdfs) pdfs = now
            } else {
                pdfs = null
            }
        }
    }
    // Read as it shows and as the app comes back (All files access may have been given or taken meanwhile).
    LifecycleResumeEffect(Unit) {
        refresh()
        onPauseOrDispose { }
    }
    // The system's index watched only while this shows (and only when it's what's listed): a change read a second later.
    DisposableEffect(granted) {
        if (!granted) return@DisposableEffect onDispose { }
        var later: Job? = null
        val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
            override fun onChange(selfChange: Boolean) {
                later?.cancel()
                later = scope.launch {
                    delay(1000)
                    refresh()
                }
            }
        }
        context.contentResolver.registerContentObserver(MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL), true, observer)
        onDispose {
            later?.cancel()
            context.contentResolver.unregisterContentObserver(observer)
        }
    }
    val pickFolder = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { tree ->
        if (tree != null) {
            runCatching { context.contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION) }
            scope.launch {
                withContext(Dispatchers.IO) { AllPdfs.addFolder(context, tree) }
                refresh()
            }
        }
    }
    // Android 11 and later (Android 10 has no All files access: Add folder alone).
    val listAll: (() -> Unit)? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) ({ context.startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.fromParts("package", context.packageName, null))) }) else null
    val addFolder = { pickFolder.launch(null) }

    if (!granted && folders.isEmpty()) {
        // Nothing listed yet: what each way does, one above the other, neither the main one.
        EmptyBlock(Modifier.fillMaxHeight().padding(bottom = bottom)) {
            Text(stringResource(R.string.all_pdfs_about), style = MaterialTheme.typography.bodyLarge, color = t.text, textAlign = TextAlign.Center)
            Spacer(Modifier.height(24.dp))
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (listAll != null) NeutralButton(stringResource(R.string.all_pdfs_list_all), listAll, Modifier.fillMaxWidth())
                NeutralButton(stringResource(R.string.all_pdfs_add_folder), addFolder, Modifier.fillMaxWidth())
            }
        }
        return
    }
    // The picked folders, each with Remove (its PDFs leave the list; the files stay).
    var showFolders by remember { mutableStateOf(false) }
    if (showFolders) {
        AlertDialog(
            onDismissRequest = { showFolders = false },
            containerColor = t.bgBase,
            title = { Text(stringResource(R.string.all_pdfs_folders_title), color = t.text) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    Text(stringResource(R.string.all_pdfs_folders_about), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
                    Spacer(Modifier.heightIn(min = 8.dp))
                    for (f in folders) {
                        Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                            Text(AllPdfs.folderName(f), Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, color = t.text, maxLines = 2, overflow = TextOverflow.MiddleEllipsis)
                            TextButton(onClick = {
                                scope.launch {
                                    withContext(Dispatchers.IO) { AllPdfs.removeFolder(context, f) }
                                    if (folders.size <= 1) showFolders = false
                                    refresh()
                                }
                            }) { Text(stringResource(R.string.remove), color = t.danger) }
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { showFolders = false }) { Text(stringResource(R.string.done)) } },
        )
    }
    val collator = remember { Collator.getInstance().apply { strength = Collator.PRIMARY } }
    // Filtered and sorted in memory: no query as it's typed.
    val shown = remember(pdfs, query, sort, descending, hidden) {
        val q = query.trim()
        val l = pdfs.orEmpty().let { all -> if (q.isEmpty()) all else all.filter { it.name.contains(q, ignoreCase = true) } }.filterNot { p -> hidden?.let { sameFile(p.uri, it) } == true }
        val by: Comparator<Pdf> = when (sort) {
            AllPdfs.Sort.NAME -> Comparator { a, b -> collator.compare(a.name, b.name) }
            AllPdfs.Sort.DATE -> compareBy { it.modified }
            AllPdfs.Sort.SIZE -> compareBy { it.size }
            AllPdfs.Sort.FOLDER -> Comparator<Pdf> { a, b -> collator.compare(a.folder, b.folder) }.thenComparator { a, b -> collator.compare(a.name, b.name) }
        }
        l.sortedWith(if (descending) by.reversed() else by)
    }
    Column(Modifier.fillMaxSize()) {
        Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            // Folders listed, not every PDF: another folder, or all of them after all.
            if (!granted) {
                TextButton(onClick = addFolder) { Text(stringResource(R.string.all_pdfs_add_folder), color = t.text) }
                if (listAll != null) TextButton(onClick = listAll) { Text(stringResource(R.string.all_pdfs_list_all), color = t.text) }
            }
            Spacer(Modifier.weight(1f))
            SortButton(sort, descending, onFolders = if (!granted && folders.isNotEmpty()) ({ showFolders = true }) else null) { s, d ->
                sort = s
                descending = d
                scope.launch(Dispatchers.IO) { AllPdfs.setSort(context, s, d) }
            }
        }
        val l = pdfs
        if (l != null) AnnounceCount(query, shown.size)
        when {
            l == null -> Unit
            shown.isEmpty() -> Text(
                if (query.isBlank()) stringResource(R.string.all_pdfs_none) else stringResource(R.string.all_pdfs_no_match, query.trim()),
                Modifier.padding(20.dp), style = MaterialTheme.typography.bodyLarge, color = t.textMuted,
            )
            else -> LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = bottom)) {
                items(shown, key = { it.uri.toString() }) { p -> PdfRow(p) { onOpen(p.uri) } }
            }
        }
    }
}

/** Sort: by what, and which way (each a row with a check while it's chosen); and the picked folders, when they're what's listed. */
@Composable
private fun SortButton(sort: AllPdfs.Sort, descending: Boolean, onFolders: (() -> Unit)?, onSort: (AllPdfs.Sort, Boolean) -> Unit) {
    val t = LocalTokens.current
    var open by remember { mutableStateOf(false) }
    val names = mapOf(
        AllPdfs.Sort.NAME to stringResource(R.string.sort_name),
        AllPdfs.Sort.DATE to stringResource(R.string.sort_date),
        AllPdfs.Sort.SIZE to stringResource(R.string.sort_size),
        AllPdfs.Sort.FOLDER to stringResource(R.string.sort_folder),
    )
    Box {
        TextButton(onClick = { open = true }, modifier = Modifier.heightIn(min = 48.dp)) {
            Text(stringResource(R.string.all_pdfs_sort), color = t.text, style = MaterialTheme.typography.labelLarge)
        }
        Menu(open, onDismissRequest = { open = false }) {
            @Composable
            fun item(text: String, on: Boolean, pick: () -> Unit) = DropdownMenuItem(
                text = { Text(text) },
                trailingIcon = { if (on) Icon(painterResource(R.drawable.ic_m_check), null, Modifier.size(20.dp), tint = t.text) },
                onClick = {
                    open = false
                    pick()
                },
            )
            for ((s, n) in names) item(n, s == sort) { onSort(s, descending) }
            HorizontalDivider(Modifier.padding(vertical = 4.dp), color = t.border)
            item(stringResource(R.string.sort_ascending), !descending) { onSort(sort, false) }
            item(stringResource(R.string.sort_descending), descending) { onSort(sort, true) }
            if (onFolders != null) {
                HorizontalDivider(Modifier.padding(vertical = 4.dp), color = t.border)
                item(stringResource(R.string.all_pdfs_folders), false, onFolders)
            }
        }
    }
}

/** A PDF in the list, as a recent's row: a document's icon (no thumbnails for the whole list), its name, then its folder, date and size. */
@Composable
private fun PdfRow(p: Pdf, onOpen: () -> Unit) {
    val t = LocalTokens.current
    val context = LocalContext.current
    Row(Modifier.fillMaxWidth().clickable(onClick = onOpen).padding(horizontal = 20.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(width = 44.dp, height = 58.dp).background(Color.White).border(1.dp, t.border), contentAlignment = Alignment.Center) {
            Icon(painterResource(R.drawable.ic_document), null, Modifier.size(20.dp), tint = Color(0xFF808080))
        }
        Column(Modifier.weight(1f).padding(start = 16.dp)) {
            Text(p.name, style = MaterialTheme.typography.bodyLarge, color = t.text, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
            val meta = listOfNotNull(
                p.folder.ifEmpty { null },
                DateUtils.getRelativeTimeSpanString(p.modified, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS).toString(),
                p.size.takeIf { it >= 0 }?.let { Formatter.formatShortFileSize(context, it) },
            ).joinToString(" · ")
            Text(tabularDigits(meta), style = MaterialTheme.typography.bodyMedium, color = t.textMuted, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
    }
}

/**
 * After the search stops changing (typing paused), a screen reader hears how many match in the tab showing: once,
 * not per key (and again on switching tabs with something searched).
 */
@Suppress("DEPRECATION") // announceForAccessibility: a live region would speak as each key changes the list.
@Composable
internal fun AnnounceCount(query: String, count: Int) {
    val view = LocalView.current
    val resources = LocalResources.current
    val n by rememberUpdatedState(count)
    LaunchedEffect(query) {
        if (query.isBlank()) return@LaunchedEffect
        delay(800)
        view.announceForAccessibility(resources.getQuantityString(R.plurals.search_results, n, n))
    }
}
