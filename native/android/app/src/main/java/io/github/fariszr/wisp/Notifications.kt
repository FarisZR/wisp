package io.github.fariszr.wisp

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.text.format.Formatter
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import io.github.fariszr.wisp.engine.Phase
import io.github.fariszr.wisp.engine.Transfer
import java.io.File

object Notifications {
    const val CHANNEL_TRANSFERS = "transfers"
    const val CHANNEL_RECEIVED = "received"
    const val CHANNEL_WAITING = "waiting"

    const val ONGOING_ID = 1001
    private const val RESULT_ID_BASE = 2000
    private const val WAITING_ID_BASE = 3000

    const val ACTION_CANCEL_TRANSFER = "io.github.fariszr.wisp.action.CANCEL_TRANSFER"
    const val ACTION_COPY_TEXT = "io.github.fariszr.wisp.action.COPY_TEXT"
    const val EXTRA_TRANSFER_ID = "transfer_id"
    const val EXTRA_NOTIFICATION_ID = "notification_id"
    const val EXTRA_TEXT = "text"

    fun createChannels(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannels(
            listOf(
                NotificationChannel(
                    CHANNEL_TRANSFERS,
                    context.getString(R.string.channel_transfers),
                    NotificationManager.IMPORTANCE_LOW,
                ).apply {
                    description = context.getString(R.string.channel_transfers_desc)
                    setShowBadge(false)
                },
                NotificationChannel(
                    CHANNEL_RECEIVED,
                    context.getString(R.string.channel_received),
                    NotificationManager.IMPORTANCE_DEFAULT,
                ).apply {
                    description = context.getString(R.string.channel_received_desc)
                },
                NotificationChannel(
                    CHANNEL_WAITING,
                    context.getString(R.string.channel_waiting),
                    NotificationManager.IMPORTANCE_LOW,
                ).apply {
                    description = context.getString(R.string.channel_waiting_desc)
                    setShowBadge(false)
                },
            )
        )
    }

    fun canPost(context: Context): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                return false
            }
        }
        return NotificationManagerCompat.from(context).areNotificationsEnabled()
    }

    fun buildOngoing(context: Context, transfers: List<Transfer>): Notification {
        val active = transfers.filter {
            it.phase == Phase.ACTIVE || it.phase == Phase.CONNECTING || it.phase == Phase.WAITING
        }
        val primary = active.firstOrNull { it.phase == Phase.ACTIVE } ?: active.firstOrNull()

        val title = when {
            primary == null && transfers.any { it.phase == Phase.DONE } -> "Finishing transfer"
            primary == null -> "Checking for transfers"
            primary.phase == Phase.CONNECTING && !primary.incoming ->
                "Connecting to ${primary.deviceName}"
            primary.phase == Phase.WAITING && !primary.incoming ->
                "Waiting for ${primary.deviceName}"
            primary.incoming -> "Receiving ${itemSummary(primary)} from ${primary.deviceName}"
            else -> "Sending ${itemSummary(primary)} to ${primary.deviceName}"
        }

        val totalBytes = active.sumOf { it.bytesTotal }
        val doneBytes = active.sumOf { it.bytesDone }
        val determinate = primary?.phase == Phase.ACTIVE && totalBytes > 0uL
        val percent = if (determinate) {
            ((doneBytes.toDouble() / totalBytes.toDouble()) * 100.0).toInt().coerceIn(0, 100)
        } else {
            0
        }

        val detail = when {
            active.size > 1 -> "${active.size} transfers in progress"
            determinate -> "${formatBytes(context, doneBytes)} of ${formatBytes(context, totalBytes)}"
            primary?.phase == Phase.WAITING -> "${itemSummary(primary)} will be sent when it is back"
            else -> null
        }

        val cancelIntent = cancelPendingIntent(context, primary?.id.orEmpty(), ONGOING_ID)
        val openIntent = openAppPendingIntent(context)

        if (Build.VERSION.SDK_INT >= 36) {
            val style = Notification.ProgressStyle().apply {
                if (determinate) {
                    setProgressSegments(listOf(Notification.ProgressStyle.Segment(100)))
                    setProgress(percent)
                } else {
                    setProgressIndeterminate(true)
                }
            }
            val builder = Notification.Builder(context, CHANNEL_TRANSFERS)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setCategory(Notification.CATEGORY_PROGRESS)
                .setContentIntent(openIntent)
                .setStyle(style)
            if (detail != null) builder.setContentText(detail)
            if (primary != null) {
                builder.addAction(
                    Notification.Action.Builder(null, "Cancel", cancelIntent).build()
                )
            }
            return builder.build()
        }

        val builder = NotificationCompat.Builder(context, CHANNEL_TRANSFERS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setContentIntent(openIntent)
            .setProgress(100, percent, !determinate)
        if (detail != null) builder.setContentText(detail)
        if (primary != null) {
            builder.addAction(0, "Cancel", cancelIntent)
        }
        return builder.build()
    }

    fun showWaiting(context: Context, transfer: Transfer) {
        if (!canPost(context)) return
        val id = waitingNotificationId(transfer.id)
        val builder = NotificationCompat.Builder(context, CHANNEL_WAITING)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("Waiting for ${transfer.deviceName}")
            .setContentText("${itemSummary(transfer)} will be sent when it is back")
            .setCategory(NotificationCompat.CATEGORY_STATUS)
            .setContentIntent(openAppPendingIntent(context))
            .setAutoCancel(false)
            .addAction(0, "Cancel", cancelPendingIntent(context, transfer.id, id))
        notifySafe(context, id, builder.build())
    }

    fun cancelWaiting(context: Context, transferId: String) {
        NotificationManagerCompat.from(context).cancel(waitingNotificationId(transferId))
    }

    fun showSent(context: Context, transfer: Transfer) {
        cancelWaiting(context, transfer.id)
        if (!canPost(context)) return
        val id = resultNotificationId(transfer.id)
        val builder = NotificationCompat.Builder(context, CHANNEL_WAITING)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("Sent to ${transfer.deviceName}")
            .setContentText(itemSummary(transfer))
            .setTimeoutAfter(3_000L)
            .setAutoCancel(true)
            .setContentIntent(openAppPendingIntent(context))
        notifySafe(context, id, builder.build())
    }

    fun showReceived(context: Context, transfer: Transfer) {
        if (!canPost(context)) return
        val id = resultNotificationId(transfer.id)
        val title = "From ${transfer.deviceName}"

        val text = transfer.text
        if (text != null && transfer.saved.isEmpty()) {
            val url = extractUrl(text)
            val copyPi = copyPendingIntent(context, text, id)
            val tapPi = if (url != null) {
                val viewIntent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                PendingIntent.getActivity(
                    context,
                    id,
                    viewIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                )
            } else {
                copyPi
            }
            val builder = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .setAutoCancel(true)
                .setContentIntent(tapPi)
                .addAction(0, "Copy", copyPi)
            notifySafe(context, id, builder.build())
            return
        }

        val singleFile = transfer.saved.singleOrNull()?.let(::File)?.takeIf { it.isFile }
        if (singleFile != null) {
            val uri = fileUri(context, singleFile)
            val mime = mimeTypeFor(singleFile)
            val openIntent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, mime)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            val openPi = PendingIntent.getActivity(
                context,
                id,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val shareIntent = Intent.createChooser(
                Intent(Intent.ACTION_SEND).apply {
                    type = mime
                    putExtra(Intent.EXTRA_STREAM, uri)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                },
                null,
            ).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            val sharePi = PendingIntent.getActivity(
                context,
                id + 10_000,
                shareIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )

            val builder = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(singleFile.name)
                .setAutoCancel(true)
                .setContentIntent(openPi)
                .addAction(0, "Open", openPi)
                .addAction(0, "Share", sharePi)

            if (mime.startsWith("image/")) {
                decodePreview(singleFile)?.let { bitmap ->
                    builder.setLargeIcon(bitmap)
                    builder.setStyle(
                        NotificationCompat.BigPictureStyle()
                            .bigPicture(bitmap)
                            .bigLargeIcon(null as Bitmap?)
                    )
                }
            }
            notifySafe(context, id, builder.build())
            return
        }

        val builder = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(itemSummary(transfer))
            .setAutoCancel(true)
            .setContentIntent(openAppPendingIntent(context))
        notifySafe(context, id, builder.build())
    }

    fun showFailed(context: Context, transfer: Transfer) {
        cancelWaiting(context, transfer.id)
        if (!canPost(context)) return
        val id = resultNotificationId(transfer.id)
        val title = if (transfer.incoming) {
            "Could not receive from ${transfer.deviceName}"
        } else {
            "Could not send to ${transfer.deviceName}"
        }
        val error = transfer.error?.takeIf { it.isNotBlank() } ?: "Transfer failed"
        val builder = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(error)
            .setStyle(NotificationCompat.BigTextStyle().bigText(error))
            .setAutoCancel(true)
            .setContentIntent(openAppPendingIntent(context))
        notifySafe(context, id, builder.build())
    }

    fun showSendFailed(context: Context, deviceName: String?, error: String) {
        if (!canPost(context)) return
        val title = if (!deviceName.isNullOrBlank()) {
            "Could not send to $deviceName"
        } else {
            "Could not send"
        }
        val message = error.takeIf { it.isNotBlank() } ?: "Transfer failed"
        val id = resultNotificationId("send-fail:$title:$message")
        val builder = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(message)
            .setStyle(NotificationCompat.BigTextStyle().bigText(message))
            .setAutoCancel(true)
            .setContentIntent(openAppPendingIntent(context))
        notifySafe(context, id, builder.build())
    }

    fun itemSummary(transfer: Transfer): String {
        val text = transfer.text
        if (text != null && transfer.fileCount == 0u) {
            return "text"
        }
        val count = transfer.fileCount.toInt()
        return when {
            count <= 1 -> transfer.names.firstOrNull() ?: "file"
            transfer.names.size == 1 -> transfer.names.first()
            else -> "$count files"
        }
    }

    fun formatBytes(context: Context, bytes: ULong): String {
        val clamped = bytes.coerceAtMost(Long.MAX_VALUE.toULong()).toLong()
        return Formatter.formatShortFileSize(context, clamped)
    }

    fun fileUri(context: Context, file: File): Uri =
        FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)

    fun mimeTypeFor(file: File): String {
        val ext = file.extension.lowercase()
        return if (ext.isNotEmpty()) {
            MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "*/*"
        } else {
            "*/*"
        }
    }

    fun extractUrl(text: String): String? {
        val trimmed = text.trim()
        if (trimmed.any { it.isWhitespace() }) return null
        if (!trimmed.startsWith("https://", ignoreCase = true) &&
            !trimmed.startsWith("http://", ignoreCase = true)
        ) {
            return null
        }
        val uri = runCatching { Uri.parse(trimmed) }.getOrNull() ?: return null
        return if (!uri.host.isNullOrBlank()) trimmed else null
    }

    private fun decodePreview(file: File): Bitmap? = runCatching {
        val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(file.absolutePath, opts)
        val maxDim = maxOf(opts.outWidth, opts.outHeight)
        if (maxDim <= 0) return null
        var sample = 1
        while (maxDim / sample > 1024) sample *= 2
        val decodeOpts = BitmapFactory.Options().apply { inSampleSize = sample }
        BitmapFactory.decodeFile(file.absolutePath, decodeOpts)
    }.getOrNull()

    private fun openAppPendingIntent(context: Context): PendingIntent {
        val intent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        return PendingIntent.getActivity(
            context,
            0,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun cancelPendingIntent(
        context: Context,
        transferId: String,
        notificationId: Int,
    ): PendingIntent {
        val intent = Intent(context, NotificationActionReceiver::class.java).apply {
            action = ACTION_CANCEL_TRANSFER
            putExtra(EXTRA_TRANSFER_ID, transferId)
            putExtra(EXTRA_NOTIFICATION_ID, notificationId)
        }
        return PendingIntent.getBroadcast(
            context,
            notificationId,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun copyPendingIntent(
        context: Context,
        text: String,
        notificationId: Int,
    ): PendingIntent {
        val intent = Intent(context, NotificationActionReceiver::class.java).apply {
            action = ACTION_COPY_TEXT
            putExtra(EXTRA_TEXT, text)
            putExtra(EXTRA_NOTIFICATION_ID, notificationId)
        }
        return PendingIntent.getBroadcast(
            context,
            notificationId + 20_000,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun resultNotificationId(transferId: String): Int =
        RESULT_ID_BASE + (transferId.hashCode() and 0x0FFF)

    private fun waitingNotificationId(transferId: String): Int =
        WAITING_ID_BASE + (transferId.hashCode() and 0x0FFF)

    private fun notifySafe(context: Context, id: Int, notification: Notification) {
        try {
            NotificationManagerCompat.from(context).notify(id, notification)
        } catch (_: SecurityException) {
            // Permission may have been revoked between check and notify.
        }
    }
}

class NotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val notificationId = intent.getIntExtra(Notifications.EXTRA_NOTIFICATION_ID, -1)
        when (intent.action) {
            Notifications.ACTION_CANCEL_TRANSFER -> {
                val transferId = intent.getStringExtra(Notifications.EXTRA_TRANSFER_ID).orEmpty()
                if (notificationId >= 0 && notificationId != Notifications.ONGOING_ID) {
                    NotificationManagerCompat.from(context).cancel(notificationId)
                }
                val pending = goAsync()
                context.wispCore.cancelFromNotification(transferId) {
                    pending.finish()
                }
            }
            Notifications.ACTION_COPY_TEXT -> {
                val text = intent.getStringExtra(Notifications.EXTRA_TEXT) ?: return
                val cm = context.getSystemService(ClipboardManager::class.java)
                cm.setPrimaryClip(ClipData.newPlainText("Wisp", text))
                Toast.makeText(context, "Copied", Toast.LENGTH_SHORT).show()
                if (notificationId >= 0) {
                    NotificationManagerCompat.from(context).cancel(notificationId)
                }
            }
        }
    }
}
