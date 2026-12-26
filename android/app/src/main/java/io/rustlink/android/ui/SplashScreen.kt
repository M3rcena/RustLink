package io.rustlink.android.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay

/**
 * Custom RustLink squircle app emblem matching the desktop icon:
 * solid accent squircle with symmetrical 45-degree interlocking white links.
 */
@Composable
fun BrandLogoMark(size: Dp = 56.dp) {
    Box(
        modifier = Modifier
            .size(size)
            .clip(RoundedCornerShape(size * 0.26f))
            .background(RustLinkColors.Accent),
        contentAlignment = Alignment.Center,
    ) {
        Canvas(modifier = Modifier.size(size)) {
            val w = this.size.width
            val h = this.size.height
            val strokeW = w * 0.088f
            val capW = w * 0.42f
            val capH = h * 0.24f
            val r = capH / 2f

            rotate(degrees = -45f, pivot = Offset(w / 2f, h / 2f)) {
                drawRoundRect(
                    color = Color.White.copy(alpha = 0.78f),
                    topLeft = Offset(w * 0.19f, h * 0.44f),
                    size = Size(capW, capH),
                    cornerRadius = CornerRadius(r, r),
                    style = Stroke(width = strokeW, cap = StrokeCap.Round),
                )
                drawRoundRect(
                    color = Color.White,
                    topLeft = Offset(w * 0.39f, h * 0.32f),
                    size = Size(capW, capH),
                    cornerRadius = CornerRadius(r, r),
                    style = Stroke(width = strokeW, cap = StrokeCap.Round),
                )
            }
        }
    }
}

/**
 * Clean full-screen mobile launch splash with centered logo, wordmark,
 * and circular loading indicator (no modal box or side progress bar).
 */
@Composable
fun SplashScreen(onFinished: () -> Unit) {
    LaunchedEffect(Unit) {
        delay(1350)
        onFinished()
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(RustLinkColors.BgApp)
            .systemBarsPadding(),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            BrandLogoMark(size = 84.dp)

            Spacer(modifier = Modifier.height(20.dp))

            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    text = "RUST ",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 26.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 2.sp,
                )
                Text(
                    text = "LINK",
                    color = RustLinkColors.Accent,
                    fontSize = 26.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 2.sp,
                )
            }

            Spacer(modifier = Modifier.height(32.dp))

            CircularProgressIndicator(
                modifier = Modifier.size(34.dp),
                color = RustLinkColors.Accent,
                trackColor = RustLinkColors.BgCardSecondary,
                strokeWidth = 3.5.dp,
                strokeCap = StrokeCap.Round,
            )
        }
    }
}
