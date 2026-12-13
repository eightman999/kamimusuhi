package com.furinlab.eightman.mio

import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle

/** Inline emphasis and code only. Treat HTML, URLs and unmatched delimiters as plain text. */
private val inline = Regex("""\*\*([^*\n]+)\*\*|`([^`\n]+)`""")

internal fun renderMioText(source: String): AnnotatedString = buildAnnotatedString {
    var inCode = false
    source.splitToSequence('\n').forEachIndexed { row, line ->
        if (row > 0) append("\n")
        when {
            line.startsWith("```") -> {
                inCode = !inCode
                withStyle(SpanStyle(fontFamily = FontFamily.Monospace)) { append(line) }
            }
            inCode -> withStyle(SpanStyle(fontFamily = FontFamily.Monospace)) { append(line) }
            else -> {
                var start = 0
                for (span in inline.findAll(line)) {
                    append(line.substring(start, span.range.first))
                    val bold = span.groups[1]?.value
                    if (bold != null) withStyle(SpanStyle(fontWeight = FontWeight.Bold)) { append(bold) }
                    else withStyle(SpanStyle(fontFamily = FontFamily.Monospace)) { append(span.groupValues[2]) }
                    start = span.range.last + 1
                }
                append(line.substring(start))
            }
        }
    }
}
