package com.riskymh.markdownify

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MotionScheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider

/** Saturation below this reads as grey, so there is no meaningful hue. */
private const val HUE_ACHROMATIC_SATURATION = 0.04f

/** A Samsung ramp entry must be at least this saturated ... */
private const val SAMSUNG_RAMP_MIN_SATURATION = 0.35f

/** ... and this bright (skips the near-black end of the ramp) ... */
private const val SAMSUNG_RAMP_MIN_VALUE = 0.25f

/** Hue deltas below this are imperceptible: keep the stock scheme. */
private const val HUE_ROTATION_MIN_DELTA_DEG = 6f

/** HSV hue (0..360) of an ARGB int, or -1 when achromatic. */
private fun hueOf(argb: Int): Float {
    val hsv = FloatArray(3)
    android.graphics.Color.colorToHSV(argb, hsv)
    return if (hsv[1] < HUE_ACHROMATIC_SATURATION) -1f else hsv[0]
}

/** Rotate [argb]'s hue by [delta] degrees, preserving saturation/lightness. */
private fun rotateHue(argb: Int, delta: Float): Int {
    if (delta == 0f) return argb
    val hsv = FloatArray(3)
    android.graphics.Color.colorToHSV(argb, hsv)
    hsv[0] = (hsv[0] + delta + 360f) % 360f
    return android.graphics.Color.HSVToColor(hsv)
}

/**
 * Target hue from Samsung's wallpaper-palette store: the first
 * sufficiently saturated ramp entry of "wallpapertheme_color"
 * (comma-separated ARGB ints, light->dark ramps). -1 when unreadable
 * (non-Samsung device, or the key is not exposed to third-party apps).
 */
private fun samsungPaletteHue(context: Context): Float {
    val raw = runCatching {
        android.provider.Settings.System.getString(
            context.contentResolver, "wallpapertheme_color",
        )
    }.getOrNull() ?: return -1f
    for (part in raw.split(',')) {
        val v = part.trim().toIntOrNull() ?: continue
        val hsv = FloatArray(3)
        android.graphics.Color.colorToHSV(v, hsv)
        if (hsv[1] > SAMSUNG_RAMP_MIN_SATURATION && hsv[2] > SAMSUNG_RAMP_MIN_VALUE) return hsv[0]
    }
    return -1f
}

/** Fallback target hue: the system wallpaper's primary color. */
private fun wallpaperHue(context: Context): Float {
    val argb = runCatching {
        android.app.WallpaperManager.getInstance(context)
            .getWallpaperColors(android.app.WallpaperManager.FLAG_SYSTEM)
            ?.primaryColor?.toArgb()
    }.getOrNull() ?: return -1f
    return hueOf(argb)
}

/**
 * Hue-rotate every non-error role of [base] from its own primary hue to
 * the Samsung/wallpaper target hue. Error family and scrim are semantic
 * colors and stay put. No-op when no target hue is found or the hues
 * already agree (stock Monet devices).
 */
private fun rehueToSamsungPalette(
    context: Context,
    base: androidx.compose.material3.ColorScheme,
): androidx.compose.material3.ColorScheme {
    val target = samsungPaletteHue(context).takeIf { it >= 0f }
        ?: wallpaperHue(context).takeIf { it >= 0f }
        ?: return base
    val source = hueOf(
        android.graphics.Color.argb(
            (base.primary.alpha * 255).toInt(),
            (base.primary.red * 255).toInt(),
            (base.primary.green * 255).toInt(),
            (base.primary.blue * 255).toInt(),
        ),
    ).takeIf { it >= 0f } ?: return base
    var delta = target - source
    while (delta > 180f) delta -= 360f
    while (delta < -180f) delta += 360f
    if (kotlin.math.abs(delta) < HUE_ROTATION_MIN_DELTA_DEG) return base
    fun r(c: androidx.compose.ui.graphics.Color): androidx.compose.ui.graphics.Color {
        val argb = android.graphics.Color.argb(
            (c.alpha * 255).toInt(), (c.red * 255).toInt(),
            (c.green * 255).toInt(), (c.blue * 255).toInt(),
        )
        return androidx.compose.ui.graphics.Color(rotateHue(argb, delta))
    }
    return base.copy(
        primary = r(base.primary),
        onPrimary = r(base.onPrimary),
        primaryContainer = r(base.primaryContainer),
        onPrimaryContainer = r(base.onPrimaryContainer),
        secondary = r(base.secondary),
        onSecondary = r(base.onSecondary),
        secondaryContainer = r(base.secondaryContainer),
        onSecondaryContainer = r(base.onSecondaryContainer),
        tertiary = r(base.tertiary),
        onTertiary = r(base.onTertiary),
        tertiaryContainer = r(base.tertiaryContainer),
        onTertiaryContainer = r(base.onTertiaryContainer),
        background = r(base.background),
        onBackground = r(base.onBackground),
        surface = r(base.surface),
        onSurface = r(base.onSurface),
        surfaceVariant = r(base.surfaceVariant),
        onSurfaceVariant = r(base.onSurfaceVariant),
        surfaceTint = r(base.surfaceTint),
        inverseSurface = r(base.inverseSurface),
        inverseOnSurface = r(base.inverseOnSurface),
        inversePrimary = r(base.inversePrimary),
        outline = r(base.outline),
        outlineVariant = r(base.outlineVariant),
        surfaceContainerLowest = r(base.surfaceContainerLowest),
        surfaceContainerLow = r(base.surfaceContainerLow),
        surfaceContainer = r(base.surfaceContainer),
        surfaceContainerHigh = r(base.surfaceContainerHigh),
        surfaceContainerHighest = r(base.surfaceContainerHighest),
        surfaceBright = r(base.surfaceBright),
        surfaceDim = r(base.surfaceDim),
        // Fixed roles are part of the same tonal palette.
        primaryFixed = r(base.primaryFixed),
        primaryFixedDim = r(base.primaryFixedDim),
        onPrimaryFixed = r(base.onPrimaryFixed),
        onPrimaryFixedVariant = r(base.onPrimaryFixedVariant),
        secondaryFixed = r(base.secondaryFixed),
        secondaryFixedDim = r(base.secondaryFixedDim),
        onSecondaryFixed = r(base.onSecondaryFixed),
        onSecondaryFixedVariant = r(base.onSecondaryFixedVariant),
        tertiaryFixed = r(base.tertiaryFixed),
        tertiaryFixedDim = r(base.tertiaryFixedDim),
        onTertiaryFixed = r(base.onTertiaryFixed),
        onTertiaryFixedVariant = r(base.onTertiaryFixedVariant),
    )
}

class MainActivity : ComponentActivity() {
    // Same activity-scoped ViewModel the composition obtains: incoming
    // intents are handed to it here, outside composition.
    private val storeModel: JobStoreViewModel by lazy {
        ViewModelProvider(this)[JobStoreViewModel::class.java]
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Edge-to-edge: transparent system bars plus M3
        // Scaffold/TopAppBar/SearchBar window-insets handling paint the
        // dynamic scheme behind them. Without this the framework bars stay
        // unthemed black and the platform window background leaks around
        // the panes.
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        var coreError: String? = null
        if (!CoreBridge.isAvailable) {
            // Native lib missing (debug build without scripts/build-android.sh):
            // conversions will report the job-start failure per file, but
            // say why up front instead of failing silently everywhere.
            Log.e("MainActivity", "Rust core did not load")
            coreError = "Rust core unavailable: core library failed to load"
        } else {
            try {
                NativeEngines.register(applicationContext)
            } catch (t: Throwable) {
                Log.e("MainActivity", "System engines could not be registered", t)
                coreError = "System engines unavailable: ${t.message}"
            }
        }
        val startupError = coreError
        // Deliver the launch intent only on the first creation: after a
        // rotation the payload already lives in the ViewModel, and
        // re-delivering it would import the same file twice.
        if (savedInstanceState == null) parseIntent(intent)
        setContent {
            val context = LocalContext.current
            val dark = isSystemInDarkTheme()
            val frameworkScheme = remember(dark) {
                if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
            }
            // Theme truth: framework Monet follows
            // android.theme.customization.system_palette, but Samsung One UI
            // tints its own apps from its Wallpaper-&-style palette store
            // (Settings.System "wallpapertheme_color" ramps). Third-party
            // dynamic*ColorScheme therefore returns a blue scheme while
            // every Samsung app is orange. Fix: hue-rotate the framework
            // scheme (preserving its tonal structure/lightness) to the
            // Samsung palette hue when that store is readable; fall back to
            // the wallpaper primary hue, then to the framework scheme
            // unchanged (delta ~0 on non-Samsung devices, where Monet and
            // the wallpaper agree).
            val scheme = remember(dark, frameworkScheme) {
                rehueToSamsungPalette(context, frameworkScheme)
            }
            // Seamless system bars: enableEdgeToEdge() + transparent bar
            // colors (themes.xml) are NOT sufficient on Samsung — One UI
            // paints its own black navigation-bar background over
            // transparency. Use opaque bar colors taken from the current
            // scheme's surfaceContainerLow (the exact color the Scaffold
            // container and panes paint adjacent to both bars), re-applied
            // via SideEffect when the light/dark scheme changes, with
            // contrast enforcement off (runtime flags + theme attrs) so no
            // scrim is added over them. enableEdgeToEdge() above keeps the
            // transparent-bar styling and light-icon handling; these
            // opaque colors win.
            SideEffect(scheme) {
                val barColor = scheme.surfaceContainerLow
                    .let { android.graphics.Color.argb(255, (it.red * 255).toInt(), (it.green * 255).toInt(), (it.blue * 255).toInt()) }
                window.navigationBarColor = barColor
                window.statusBarColor = barColor
                window.isNavigationBarContrastEnforced = false
                window.isStatusBarContrastEnforced = false
            }
            // M3 Expressive corner-radius scale (m3.material.io/styles/
            // shape/corner-radius-scale): official tokens are
            // 0/4/8/12/16/20(large increased)/28(extra large)/
            // 32(extra large increased)/48/full. This scale shifts the five
            // public Shapes slots one rounder than the baseline 4/8/12/16/28
            // using only those token values (8/12/20/28/32).
            val expressiveShapes = Shapes(
                extraSmall = RoundedCornerShape(8.dp),
                small = RoundedCornerShape(12.dp),
                medium = RoundedCornerShape(20.dp),
                large = RoundedCornerShape(28.dp),
                extraLarge = RoundedCornerShape(32.dp),
            )
            // Material3 1.5.0: MaterialExpressiveTheme and
            // MotionScheme.expressive() are public stable API.
            MaterialExpressiveTheme(
                colorScheme = scheme,
                motionScheme = MotionScheme.expressive(),
                shapes = expressiveShapes,
                typography = Typography(),
            ) {
                // No root paint: the surface ladder is coherent
                // (Scaffold=surface painted full-bleed including behind the
                // transparent bars, panes=surfaceContainerLow opaque, cards
                // one step up), so nothing falls through to the window
                // background.
                MarkdownifyApp(startupError = startupError)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        parseIntent(intent)
    }

    @Suppress("DEPRECATION")
    private fun parseIntent(intent: Intent?) {
        val store = storeModel.store
        when (intent?.action) {
            Intent.ACTION_VIEW -> intent.data?.let {
                store.deliverIncoming(listOf(it), emptyList())
            }
            Intent.ACTION_SEND -> {
                val stream: Uri? = intent.getParcelableExtra(Intent.EXTRA_STREAM)
                store.deliverIncoming(
                    listOfNotNull(stream),
                    listOfNotNull(intent.getStringExtra(Intent.EXTRA_TEXT)),
                )
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val streams: ArrayList<Uri>? =
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                store.deliverIncoming(
                    streams.orEmpty(),
                    listOfNotNull(intent.getStringExtra(Intent.EXTRA_TEXT)),
                )
            }
        }
    }
}
