package reader.app

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import reader.app.ui.LocalTokens

/** Over the reader after scanned pages were added: how many, and Undo (the one step they were). */
@Composable
internal fun AddedPill(count: Int, modifier: Modifier, onUndo: () -> Unit) {
    val t = LocalTokens.current
    Box(Modifier.fillMaxSize().then(modifier), contentAlignment = Alignment.BottomCenter) {
        Pill(Modifier.padding(horizontal = 16.dp).semantics { liveRegion = LiveRegionMode.Polite }) {
            PillText(pluralStringResource(R.plurals.pages_added, count, count), style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"))
            Text("·", style = MaterialTheme.typography.labelLarge, color = t.textMuted)
            PillButton(stringResource(R.string.undo), onUndo)
        }
    }
}
