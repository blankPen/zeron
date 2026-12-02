package sh.zeron.android.ui

import androidx.annotation.DrawableRes
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.LoadingIndicator
import androidx.compose.material3.MaterialShapes
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SegmentedListItem
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.toShape
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import sh.zeron.android.design.HarnessMark
import sh.zeron.android.design.LocalDarkTheme
import sh.zeron.android.design.ProjectColors
import sh.zeron.android.design.ZIcon
import sh.zeron.android.design.ZIcons
import uniffi.zeron_core.ChatIndicator
import uniffi.zeron_core.SessionRow
import uniffi.zeron_core.UsageWindowInfo
import uniffi.zeron_core.projectColorIndex
import kotlin.math.roundToInt

/**
 * Grouped-list corners (Android 16 settings style): the group's outer
 * corners are large, the seams between items small.
 */
fun segmentShape(index: Int, count: Int, outer: Dp = 24.dp, inner: Dp = 6.dp): Shape {
    val top = if (index == 0) outer else inner
    val bottom = if (index == count - 1) outer else inner
    return RoundedCornerShape(topStart = top, topEnd = top, bottomStart = bottom, bottomEnd = bottom)
}

/** A section title above a group. */
@Composable
fun SectionHeader(text: String, modifier: Modifier = Modifier, trailing: @Composable (() -> Unit)? = null) {
    Box(modifier.fillMaxWidth().padding(start = 20.dp, end = 12.dp, top = 20.dp, bottom = 8.dp)) {
        Text(
            text,
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.primary,
            modifier = Modifier.align(Alignment.CenterStart),
        )
        trailing?.let { Box(Modifier.align(Alignment.CenterEnd)) { it() } }
    }
}

/**
 * A group of items with segmented corners and 2dp seams.
 */
@Composable
fun SegmentedGroup(
    count: Int,
    modifier: Modifier = Modifier,
    item: @Composable (index: Int, shape: Shape) -> Unit,
) {
    Column(modifier.padding(horizontal = 12.dp)) {
        for (i in 0 until count) {
            item(i, segmentShape(i, count))
            if (i < count - 1) Spacer(Modifier.height(2.dp))
        }
    }
}

/** Project monogram tile, toned by the core's stable project color. */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun ProjectTile(name: String?, colorIndex: Int, size: Dp = 40.dp, modifier: Modifier = Modifier) {
    val tone = ProjectColors.color(colorIndex, LocalDarkTheme.current)
    // Expressive shapes: projects are "cookies", projectless sessions a circle.
    val shape = when {
        name == null -> CircleShape
        size < 28.dp -> RoundedCornerShape(size * 0.28f)
        else -> MaterialShapes.Cookie9Sided.toShape()
    }
    Box(
        modifier.size(size).clip(shape).background(tone.copy(alpha = 0.16f)),
        contentAlignment = Alignment.Center,
    ) {
        if (name != null) {
            val fontSize = (size.value * if (size < 28.dp) 0.62f else 0.42f).sp
            Text(
                name.trim().take(1).uppercase(),
                color = tone,
                fontWeight = FontWeight.SemiBold,
                fontSize = fontSize,
                style = androidx.compose.ui.text.TextStyle(
                    lineHeight = fontSize,
                    lineHeightStyle = androidx.compose.ui.text.style.LineHeightStyle(
                        androidx.compose.ui.text.style.LineHeightStyle.Alignment.Center,
                        androidx.compose.ui.text.style.LineHeightStyle.Trim.Both,
                    ),
                ),
            )
        } else {
            sh.zeron.android.design.ZIcon(sh.zeron.android.design.ZIcons.Home, null, Modifier.size(size * 0.5f), tint = tone)
        }
    }
}

fun SessionRow.colorIndex(): Int = (project?.colorIndex ?: projectColorIndex("home")).toInt()

@Composable
fun successColor(): Color = if (LocalDarkTheme.current) Color(0xFF34D399) else Color(0xFF15803D)

@Composable
fun warningColor(): Color = if (LocalDarkTheme.current) Color(0xFFFACC15) else Color(0xFFA16207)

/** Live status at the trailing edge of a session row (desktop wording). */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun StatusLabel(row: SessionRow) {
    @Composable
    fun label(text: String, color: Color, dot: Boolean) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (dot) {
                Box(Modifier.size(7.dp).clip(CircleShape).background(color))
            } else {
                sh.zeron.android.design.ZIcon(sh.zeron.android.design.ZIcons.Check, null, Modifier.size(15.dp), tint = color)
            }
            Spacer(Modifier.width(5.dp))
            Text(text, style = MaterialTheme.typography.labelLarge, color = color)
        }
    }
    // A send that never reached the host outranks the live state; a finished
    // run reads Done only until it's been seen.
    if (row.sendState == uniffi.zeron_core.SendState.FAILED) return label("Failed", MaterialTheme.colorScheme.error, dot = true)
    when (row.indicator) {
        // (Waiting on background work is drawn as Working, as on desktop and iOS.)
        ChatIndicator.WORKING, ChatIndicator.WAITING -> LoadingIndicator(Modifier.size(26.dp))
        ChatIndicator.AWAITING_INPUT -> label("Input", MaterialTheme.colorScheme.primary, dot = true)
        ChatIndicator.ERRORED -> label("Failed", MaterialTheme.colorScheme.error, dot = true)
        ChatIndicator.COMPLETED, ChatIndicator.IDLE -> if (row.indicator == ChatIndicator.COMPLETED && row.unseen) label("Done", successColor(), dot = false) else Row(verticalAlignment = Alignment.CenterVertically) {
            if (row.unseen) {
                Box(Modifier.size(7.dp).clip(CircleShape).background(MaterialTheme.colorScheme.primary))
                Spacer(Modifier.width(5.dp))
            }
            Text(row.timeLabel, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.outline)
        }
    }
}

/** The composer's surface: bright in light (like a sheet of paper), raised in dark. */
@Composable
fun composerContainer(): Color =
    if (LocalDarkTheme.current) MaterialTheme.colorScheme.surfaceContainerHigh else MaterialTheme.colorScheme.surfaceContainerLowest

@Composable
fun chipContainer(): Color =
    if (LocalDarkTheme.current) MaterialTheme.colorScheme.surfaceContainerHighest else MaterialTheme.colorScheme.surfaceContainer

/** Segmented list shapes, with a lone item rounded like a whole group. */
@Composable
fun segmentedShapes(index: Int, count: Int): androidx.compose.material3.ListItemShapes =
    if (count == 1) {
        androidx.compose.material3.ListItemDefaults.shapes(shape = RoundedCornerShape(24.dp))
    } else {
        androidx.compose.material3.ListItemDefaults.segmentedShapes(index, count)
    }

/** Inside a full-screen dialog: status and navigation bar icons that read on the page (dark on light). */
@Composable
fun DialogSystemBars(lightIcons: Boolean = LocalDarkTheme.current) {
    val view = androidx.compose.ui.platform.LocalView.current
    androidx.compose.runtime.SideEffect {
        val window = (view.parent as? androidx.compose.ui.window.DialogWindowProvider)?.window ?: return@SideEffect
        androidx.core.view.WindowCompat.getInsetsController(window, view).apply {
            isAppearanceLightStatusBars = !lightIcons
            isAppearanceLightNavigationBars = !lightIcons
        }
    }
}

/** Whose agent logins a page shows: a device's CLIs. */
sealed interface AccountsTarget {
    val harness: String
    val label: String

    data class Device(val deviceId: String, val name: String, override val harness: String, override val label: String) : AccountsTarget

    /** As a route argument (`device:<id>:<harness>`). */
    fun encode(): String = when (this) {
        is Device -> "device:$deviceId:$harness"
    }

    companion object {
        fun decode(value: String, deviceName: (String) -> String): AccountsTarget? {
            val parts = value.split(':')
            return when (parts.firstOrNull()) {
                "device" -> {
                    val id = parts.getOrNull(1) ?: return null
                    val harness = parts.getOrNull(2) ?: return null
                    Device(id, deviceName(id), harness, uniffi.zeron_core.agentLoginRules(harness).name.ifEmpty { harness })
                }
                else -> null
            }
        }
    }
}

/**
 * A Settings-style page: a round back button, the big expressive title over
 * a muted line, then grouped cards.
 */
@Composable
fun SettingsPage(
    title: String,
    subtitle: String?,
    onBack: (() -> Unit)?,
    modifier: Modifier = Modifier,
    actions: @Composable androidx.compose.foundation.layout.RowScope.() -> Unit = {},
    content: LazyListScope.() -> Unit,
) {
    val list = rememberLazyListState()
    Box(modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
        LazyColumn(
            state = list,
            contentPadding = PaddingValues(
                top = WindowInsets.statusBars.asPaddingValues().calculateTopPadding() + 8.dp,
                bottom = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding() + 32.dp,
            ),
            modifier = Modifier.fillMaxSize(),
        ) {
            if (onBack != null) {
                item("back") {
                    Box(Modifier.padding(start = 12.dp, top = 4.dp)) {
                        TonalCircleButton(ZIcons.Back, "Back", onClick = onBack, container = MaterialTheme.colorScheme.surfaceContainerHighest)
                    }
                }
            }
            item("header") { ScreenHeader(title, subtitle, actions = actions) }
            content()
        }
        StatusBarScrim(list)
    }
}

/** A titled group of cards on a [SettingsPage]. */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
fun LazyListScope.settingsSection(title: String, footer: String? = null, key: String = title, content: @Composable ColumnScope.() -> Unit) {
    item(key) {
        Column {
            Text(
                title,
                style = MaterialTheme.typography.titleSmallEmphasized,
                color = MaterialTheme.colorScheme.primary,
                modifier = Modifier.padding(start = 28.dp, top = 24.dp, bottom = 8.dp),
            )
            Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(ListItemDefaults.SegmentedGap), content = content)
            footer?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(start = 28.dp, end = 28.dp, top = 8.dp))
            }
        }
    }
}

/** One grouped row: a tile, a title over a muted line, and a trailing accessory. */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun SettingsRow(
    index: Int,
    count: Int,
    title: String,
    detail: String? = null,
    leading: (@Composable () -> Unit)? = null,
    trailing: (@Composable () -> Unit)? = null,
    enabled: Boolean = true,
    titleColor: Color = Color.Unspecified,
    onClick: (() -> Unit)? = null,
) {
    SegmentedListItem(
        onClick = { onClick?.invoke() },
        enabled = enabled && onClick != null,
        shapes = segmentedShapes(index, count),
        colors = ListItemDefaults.segmentedColors(containerColor = cardColor(), disabledContainerColor = cardColor()),
        leadingContent = leading,
        supportingContent = detail?.let { { Text(it, maxLines = 3, overflow = TextOverflow.Ellipsis) } },
        trailingContent = trailing ?: if (onClick != null) {
            { Chevron() }
        } else {
            null
        },
    ) { Text(title, color = if (titleColor == Color.Unspecified) MaterialTheme.colorScheme.onSurface else titleColor, maxLines = 2, overflow = TextOverflow.Ellipsis) }
}

@Composable
fun Chevron() = ZIcon(ZIcons.ChevronRight, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.outline)

/** An agent's brand mark on a tile (Claude Code, Codex, …). */
@Composable
fun AgentTile(harness: String?, size: Dp = 40.dp) {
    Box(Modifier.size(size).clip(RoundedCornerShape(size * 0.35f)).background(chipContainer()), contentAlignment = Alignment.Center) {
        HarnessMark(harness, size * 0.55f, tint = MaterialTheme.colorScheme.onSurface)
    }
}

/** The filled capsule: the one way forward. */
@Composable
fun PrimaryCapsule(text: String, onClick: () -> Unit, modifier: Modifier = Modifier, @DrawableRes icon: Int? = null, enabled: Boolean = true, busy: Boolean = false) {
    Button(
        onClick = onClick,
        enabled = enabled && !busy,
        shape = CircleShape,
        contentPadding = PaddingValues(horizontal = 24.dp),
        modifier = modifier.fillMaxWidth().heightIn(min = 56.dp),
    ) { CapsuleContent(text, icon, busy) }
}

/** A text-only button ("Skip for now"). */
@Composable
fun PlainCapsule(text: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    TextButton(onClick = onClick, modifier = modifier.fillMaxWidth().heightIn(min = 48.dp)) {
        Text(text, style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
private fun CapsuleContent(text: String, @DrawableRes icon: Int?, busy: Boolean) {
    if (busy) {
        LoadingIndicator(Modifier.size(28.dp), color = ButtonDefaults.buttonColors().contentColor)
        return
    }
    icon?.let {
        ZIcon(it, null, Modifier.size(20.dp))
        Spacer(Modifier.width(8.dp))
    }
    Text(text, style = MaterialTheme.typography.titleMedium)
}

/** One plan window's use ("Session · 42% · resets 4:10 PM"). */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun UsageBar(window: UsageWindowInfo, modifier: Modifier = Modifier) {
    val used = window.usedFraction.coerceIn(0f, 1f)
    val tone = when {
        used >= 0.9f -> MaterialTheme.colorScheme.error
        used >= 0.7f -> Color(0xFFD97706)
        else -> MaterialTheme.colorScheme.primary
    }
    Column(modifier.fillMaxWidth()) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(window.label, style = MaterialTheme.typography.labelLarge, maxLines = 1, softWrap = false)
            Spacer(Modifier.width(8.dp))
            Text(
                listOfNotNull("${(used * 100).roundToInt()}% used", window.resetsAtMs?.let { "resets ${resetLabel(it)}" }).joinToString(" · "),
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.End,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
        }
        Spacer(Modifier.height(6.dp))
        LinearWavyProgressIndicator(
            progress = { used },
            color = tone,
            trackColor = tone.copy(alpha = 0.18f),
            modifier = Modifier.fillMaxWidth(),
        )
    }
}

/** "4:10 PM" today, "Tue" this week, else "Mar 3". */
fun resetLabel(ms: Long, now: Long = System.currentTimeMillis()): String {
    val delta = ms - now
    val pattern = when {
        delta < 20 * 3_600_000L -> "h:mm a"
        delta < 6 * 86_400_000L -> "EEE"
        else -> "MMM d"
    }
    return java.text.SimpleDateFormat(pattern, java.util.Locale.getDefault()).format(java.util.Date(ms))
}

/** A small "Done"/"Connected" check label for a row's trailing edge. */
@Composable
fun DoneLabel(text: String) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        ZIcon(ZIcons.Check, null, Modifier.size(16.dp), tint = successColor())
        Spacer(Modifier.width(4.dp))
        Text(text, style = MaterialTheme.typography.labelLarge, color = successColor())
    }
}
