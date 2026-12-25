package io.github.fariszr.wisp.ui

import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.ImageFormat
import androidx.camera.core.ImageProxy
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.EncodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel

internal object QrCode {
    fun render(content: String, sizePx: Int): Bitmap? {
        if (content.isBlank() || sizePx <= 0) return null
        return runCatching {
            val hints = mapOf(
                EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M,
                EncodeHintType.MARGIN to 1,
                EncodeHintType.CHARACTER_SET to "UTF-8",
            )
            val matrix = QRCodeWriter().encode(content, BarcodeFormat.QR_CODE, sizePx, sizePx, hints)
            val pixels = IntArray(sizePx * sizePx)
            for (y in 0 until sizePx) {
                val row = y * sizePx
                for (x in 0 until sizePx) {
                    pixels[row + x] = if (matrix[x, y]) Color.BLACK else Color.WHITE
                }
            }
            Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888).apply {
                setPixels(pixels, 0, sizePx, 0, 0, sizePx, sizePx)
            }
        }.getOrNull()
    }

    class Decoder {
        private val reader = MultiFormatReader().apply {
            setHints(
                mapOf(
                    DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
                    DecodeHintType.TRY_HARDER to true,
                )
            )
        }
        private var buffer = ByteArray(0)

        fun decode(image: ImageProxy): String? {
            if (image.format != ImageFormat.YUV_420_888 &&
                image.format != ImageFormat.YUV_422_888 &&
                image.format != ImageFormat.YUV_444_888
            ) {
                return null
            }
            val plane = image.planes.firstOrNull() ?: return null
            val width = image.width
            val height = image.height
            val rowStride = plane.rowStride
            val yBuf = plane.buffer
            val needed = width * height
            if (buffer.size < needed) {
                buffer = ByteArray(needed)
            }
            if (rowStride == width) {
                yBuf.get(buffer, 0, needed)
            } else {
                var dst = 0
                for (row in 0 until height) {
                    yBuf.position(row * rowStride)
                    yBuf.get(buffer, dst, width)
                    dst += width
                }
            }
            val source = PlanarYUVLuminanceSource(
                buffer,
                width,
                height,
                0,
                0,
                width,
                height,
                false,
            )
            return runCatching {
                reader.decodeWithState(BinaryBitmap(HybridBinarizer(source))).text
            }.getOrNull().also {
                reader.reset()
            }
        }
    }
}
