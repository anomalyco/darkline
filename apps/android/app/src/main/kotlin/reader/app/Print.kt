package reader.app

import android.os.Bundle
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.print.PageRange
import android.print.PrintAttributes
import android.print.PrintDocumentAdapter
import android.print.PrintDocumentInfo
import java.io.FileOutputStream
import java.io.InputStream
import kotlin.concurrent.thread

/**
 * Prints the original PDF as it is: the print system's preview and spooler read its bytes, which
 * [open] gives (copied on a thread of its own), so nothing is drawn or re-encoded here. A scripted
 * document's are its print copy (no form, actions or scripts left: ReaderModel.printCopy), and
 * [finished] hears the print dialog close (its Did Print scripts).
 */
class PdfPrint(private val name: String, private val pages: Int, private val open: () -> InputStream, private val finished: () -> Unit = {}) : PrintDocumentAdapter() {
    override fun onFinish() = finished()

    private val main = Handler(Looper.getMainLooper())

    override fun onLayout(old: PrintAttributes?, new: PrintAttributes, cancel: CancellationSignal, callback: LayoutResultCallback, extras: Bundle?) {
        if (cancel.isCanceled) return callback.onLayoutCancelled()
        val info = PrintDocumentInfo.Builder(name).setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT).setPageCount(pages).build()
        // The bytes are the same whatever the paper: only the first layout changes anything.
        callback.onLayoutFinished(info, old == null)
    }

    override fun onWrite(ranges: Array<out PageRange>, destination: ParcelFileDescriptor, cancel: CancellationSignal, callback: WriteResultCallback) {
        thread(name = "print") {
            val failure = runCatching {
                open().use { input -> FileOutputStream(destination.fileDescriptor).use { input.copyTo(it) } }
            }.exceptionOrNull()
            main.post {
                when {
                    cancel.isCanceled -> callback.onWriteCancelled()
                    failure != null -> callback.onWriteFailed(failure.message)
                    // The whole document: the print system keeps the pages asked for.
                    else -> callback.onWriteFinished(arrayOf(PageRange.ALL_PAGES))
                }
            }
        }
    }
}
