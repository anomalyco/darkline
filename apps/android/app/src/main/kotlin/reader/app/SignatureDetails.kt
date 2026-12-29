package reader.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import org.json.JSONArray
import org.json.JSONObject
import reader.app.ui.LocalTokens
import androidx.compose.ui.graphics.luminance
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import reader.app.ui.rememberOpenSheet

/**
 * The signature details sheet: verifies the saved document's signatures offline and shows each
 * one's integrity, signer, trust and eIDAS qualification. The QES/QESeal capsule shows only when
 * the signature is intact, trusted and not revoked.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SignatureDetailsSheet(state: ReaderModel.SignatureCheck, onRetry: () -> Unit, onDismiss: () -> Unit) {
    val t = LocalTokens.current
    val title = stringResource(R.string.signatures_title)
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberOpenSheet(), containerColor = t.bgBase, shape = RoundedCornerShape(topStart = 10.dp, topEnd = 10.dp)) {
        Column(
            Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).windowInsetsPadding(WindowInsets.navigationBars)
                .padding(start = 20.dp, end = 20.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium, color = t.text)
            when (state) {
                ReaderModel.SignatureCheck.Loading -> Box(Modifier.fillMaxWidth().padding(vertical = 24.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(Modifier.size(24.dp).semantics { contentDescription = title }, color = t.textMuted, strokeWidth = 2.dp)
                }
                ReaderModel.SignatureCheck.Failed -> {
                    Text(stringResource(R.string.signature_read_failed), style = MaterialTheme.typography.bodyLarge, color = t.danger)
                    TextButton(onClick = onRetry, modifier = Modifier.fillMaxWidth().height(48.dp), shape = MaterialTheme.shapes.small) {
                        Text(stringResource(R.string.try_again), color = t.text)
                    }
                }
                is ReaderModel.SignatureCheck.Loaded -> {
                    val reports = remember(state.json) {
                        runCatching {
                            val array = JSONArray(state.json)
                            List(array.length()) { i -> array.optJSONObject(i) }.filterNotNull()
                        }.getOrNull()
                    }
                    if (reports == null) {
                        Text(stringResource(R.string.signature_read_failed), style = MaterialTheme.typography.bodyLarge, color = t.danger)
                        TextButton(onClick = onRetry, modifier = Modifier.fillMaxWidth().height(48.dp), shape = MaterialTheme.shapes.small) {
                            Text(stringResource(R.string.try_again), color = t.text)
                        }
                    } else if (reports.isEmpty()) {
                        Text(stringResource(R.string.signature_empty), style = MaterialTheme.typography.bodyLarge, color = t.textMuted)
                    } else {
                        reports.forEachIndexed { i, report ->
                            if (i > 0) HorizontalDivider(color = t.border)
                            SignatureReport(report, i)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SignatureReport(report: JSONObject, index: Int) {
    val t = LocalTokens.current
    val v = report.obj("verification") ?: report
    val integrity = v.str("integrity").orEmpty()
    val revoked = v.str("revocation") == "revoked"
    val contentChanged = v.opt("content_changed") == true
    val trusted = v.str("trust") == "trusted"
    val untrusted = v.str("trust") == "untrusted"
    val statusLabel = when (integrity) {
        "valid" -> R.string.signature_intact
        "invalid" -> if (contentChanged) R.string.signature_tampered else R.string.signature_invalid
        else -> R.string.signature_invalid
    }
    val statusColor = if (integrity == "valid") t.text else t.danger
    val trustLabel = when {
        revoked -> R.string.sig_panel_revoked
        trusted -> R.string.signature_trusted
        untrusted -> R.string.signature_untrusted
        else -> R.string.signature_unchecked
    }
    val trustColor = when {
        revoked -> t.danger
        trusted -> t.text
        untrusted -> t.warning
        else -> t.textMuted
    }
    val gated = integrity == "valid" && trusted && !revoked
    val cert = report.obj("certificate")
    val signer = cert?.str("common_name")?.let(::clean)?.takeIf { it.isNotEmpty() }
        ?: report.str("signer")?.let(::clean)?.takeIf { it.isNotEmpty() }
        ?: cert?.str("subject")?.let(::clean)?.takeIf { it.isNotEmpty() }
    val time = report.str("signing_time")?.let(::clean)?.takeIf { it.isNotEmpty() }?.let(::formatSigningTime)
    val issuer = cert?.str("issuer")?.let(::clean)?.takeIf { it.isNotEmpty() }

    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text(stringResource(R.string.signature_n, (index + 1).toString()), style = MaterialTheme.typography.titleSmall, color = t.text)
        Text(stringResource(statusLabel), style = MaterialTheme.typography.bodyLarge, color = statusColor, fontWeight = FontWeight.Medium)
        signer?.let { Fact(stringResource(R.string.signature_signer), it, t.text) }
        time?.let { Fact(stringResource(R.string.signature_time), it, t.text) }
        issuer?.let { Fact(stringResource(R.string.signature_issuer), it, t.text) }
        Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(stringResource(R.string.signature_trust), style = MaterialTheme.typography.labelMedium, color = t.textMuted)
            Text(stringResource(trustLabel), style = MaterialTheme.typography.bodyLarge, color = trustColor)
            if (v.str("trust_reason") == "eutl") {
                Text(stringResource(R.string.sig_panel_eutl), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
            }
        }
        v.obj("qualification")?.let { Qualification(it, gated) }
    }
}

@Composable
private fun Fact(label: String, value: String, valueColor: Color) {
    val t = LocalTokens.current
    Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(label, style = MaterialTheme.typography.labelMedium, color = t.textMuted)
        Text(value, style = MaterialTheme.typography.bodyLarge, color = valueColor)
    }
}

@Composable
private fun Qualification(q: JSONObject, gated: Boolean) {
    val t = LocalTokens.current
    val level = q.str("level").orEmpty()
    val reason = q.str("reason").orEmpty()
    val positive = level == "qes" || level == "qeseal" || level == "ades_qc" || level == "adeseal_qc" || level == "ades"
    val badge = if (gated) {
        when (level) {
            "qes" -> R.string.sig_qual_badge_qes
            "qeseal" -> R.string.sig_qual_badge_qeseal
            else -> null
        }
    } else {
        null
    }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(stringResource(R.string.sig_qual_label), style = MaterialTheme.typography.labelMedium, color = t.textMuted)
                if (badge != null) QualifiedBadge(stringResource(badge))
            }
            Text(
                stringResource(qualificationLabel(level, reason)),
                style = MaterialTheme.typography.bodyLarge,
                color = if (positive) t.text else t.textMuted,
                fontWeight = if (positive) FontWeight.Medium else null,
            )
            Text(qualificationReason(q), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
        }
        val territory = q.str("territory")?.let(::clean)?.takeIf { it.isNotEmpty() }
        val tsp = q.str("tsp_name")?.let(::clean)?.takeIf { it.isNotEmpty() }
        if (tsp != null) {
            val value = if (territory != null) "$tsp ($territory)" else tsp
            Fact(stringResource(R.string.sig_qual_tsp), value, t.text)
        }
        val type = when (q.str("qc_type")) {
            "esign" -> R.string.sig_qual_type_esign
            "eseal" -> R.string.sig_qual_type_eseal
            "web" -> R.string.sig_qual_type_web
            else -> null
        }
        if (type != null) Fact(stringResource(R.string.sig_qual_type), stringResource(type), t.text)
        if (q.optBoolean("qc_compliance") || q.optBoolean("qscd")) {
            val qscd = q.optBoolean("qscd")
            Fact(
                stringResource(R.string.sig_qual_device),
                stringResource(if (qscd) R.string.sig_qual_device_qscd else R.string.sig_qual_device_other),
                if (qscd) t.text else t.textMuted,
            )
        }
        if (q.optBoolean("qualified_timestamp")) {
            Fact(stringResource(R.string.sig_qual_timestamp), stringResource(R.string.present), t.text)
        }
        if (q.has("retention_years") && !q.isNull("retention_years")) {
            val years = q.optInt("retention_years", -1)
            if (years >= 0) {
                Fact(stringResource(R.string.sig_qual_retention), stringResource(R.string.sig_qual_retention_years, years.toString()), t.text)
            }
        }
    }
}

@Composable
private fun QualifiedBadge(words: String) {
    val t = LocalTokens.current
    val shape = RoundedCornerShape(50)
    val ink = if (t.bgBase.luminance() < 0.5f) Color(0xFF4ADE80) else Color(0xFF15743A)
    Row(
        Modifier.clip(shape).background(ink.copy(alpha = 0.12f)).border(1.dp, ink.copy(alpha = 0.35f), shape)
            .padding(horizontal = 8.dp, vertical = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(words, style = MaterialTheme.typography.labelSmall, color = ink, fontWeight = FontWeight.Medium)
    }
}

private fun qualificationLabel(level: String, reason: String): Int = when (level) {
    "qes" -> R.string.sig_qual_qes
    "qeseal" -> R.string.sig_qual_qeseal
    "ades_qc" -> R.string.sig_qual_ades_qc
    "adeseal_qc" -> R.string.sig_qual_adeseal_qc
    "ades" -> R.string.sig_qual_ades
    "not_checked" -> R.string.sig_qual_not_checked
    else -> if (reason == "not_in_list") R.string.sig_qual_not_listed else R.string.sig_qual_unknown
}

@Composable
private fun qualificationReason(q: JSONObject): String {
    val country = q.str("territory")?.let(::clean).orEmpty()
    return when (q.str("reason")) {
        "granted_qscd" -> stringResource(R.string.sig_qual_reason_granted_qscd, country)
        "granted_no_qscd" -> stringResource(R.string.sig_qual_reason_granted_no_qscd, country)
        "withdrawn_at_signing" -> stringResource(R.string.sig_qual_reason_withdrawn_signing, country)
        "withdrawn_at_issuance" -> stringResource(R.string.sig_qual_reason_withdrawn_issuance, country)
        "not_in_list" -> stringResource(R.string.sig_qual_reason_not_in_list)
        "list_unavailable" -> stringResource(R.string.sig_qual_reason_list_unavailable, country)
        "not_qualified" -> stringResource(R.string.sig_qual_reason_not_qualified, country)
        "non_eu" -> stringResource(R.string.sig_qual_reason_non_eu)
        "web_cert" -> stringResource(R.string.sig_qual_reason_web)
        "eutl_disabled" -> stringResource(R.string.sig_qual_reason_unavailable)
        "no_qc", "no_qc_statements" -> stringResource(R.string.sig_qual_reason_no_qc)
        "type_mismatch" -> stringResource(R.string.sig_qual_reason_type_mismatch)
        "signature_invalid" -> stringResource(R.string.sig_qual_reason_invalid)
        "revoked" -> stringResource(R.string.sig_qual_reason_revoked)
        else -> stringResource(R.string.sig_qual_reason_indeterminate)
    }
}

private fun formatSigningTime(raw: String): String =
    runCatching {
        val local = OffsetDateTime.parse(raw).atZoneSameInstant(ZoneId.systemDefault())
        DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).format(local)
    }.getOrDefault(raw)

private fun JSONObject.str(key: String): String? {
    if (!has(key) || isNull(key)) return null
    return optString(key).takeIf { it.isNotEmpty() }
}

private fun JSONObject.obj(key: String): JSONObject? {
    if (!has(key) || isNull(key)) return null
    return optJSONObject(key)
}

/** Drops control, bidi and zero-width characters from document text, and caps its length. */
private fun clean(s: String): String = buildString {
    for (c in s) {
        val code = c.code
        if (code <= 0x1f || code in 0x7f..0x9f || code == 0x61c || code == 0x180e || code in 0x200b..0x200f ||
            code in 0x2028..0x202e || code in 0x2060..0x206f || code == 0xfeff
        ) {
            continue
        }
        append(c)
        if (length >= MAX_TEXT) break
    }
}

private const val MAX_TEXT = 2048
