package io.github.fariszr.wisp

import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.IntentCompat
import androidx.lifecycle.lifecycleScope
import io.github.fariszr.wisp.engine.Device
import io.github.fariszr.wisp.ui.DeviceTile
import io.github.fariszr.wisp.ui.WispTheme
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

class ShareActivity : ComponentActivity() {
    private var lease: Core.Lease? = null

    private data class Payload(
        val uris: List<Uri>,
        val text: String?,
    ) {
        val summary: String
            get() = when {
                uris.size == 1 -> uris.first().lastPathSegment?.substringAfterLast('/') ?: "1 file"
                uris.size > 1 -> "${uris.size} files"
                !text.isNullOrBlank() -> text.trim().lineSequence().firstOrNull()?.take(60).orEmpty()
                else -> ""
            }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val payload = extractPayload(intent)
        if (payload == null) {
            finish()
            return
        }

        val shortcutId = intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID)
        if (!shortcutId.isNullOrBlank()) {
            sendImmediate(shortcutId, wispCore.cachedDeviceName(shortcutId), payload)
            return
        }

        lease = wispCore.acquire("ShareActivity")
        lifecycleScope.launch {
            val devices = runCatching {
                wispCore.withEngine("share-devices") { it.devices() }
            }.getOrDefault(emptyList())

            when {
                devices.size == 1 -> {
                    val only = devices.first()
                    sendImmediate(only.id, only.name, payload)
                }
                devices.isEmpty() -> {
                    launchPairingWithPayload(payload)
                    finish()
                }
                else -> {
                    showPickerSheet(devices, payload)
                }
            }
        }
    }

    override fun onDestroy() {
        lease?.close()
        lease = null
        super.onDestroy()
    }

    private fun sendImmediate(deviceId: String, deviceName: String, payload: Payload) {
        try {
            if (payload.uris.isNotEmpty()) {
                val opened = Core.openFilesFromUris(this, payload.uris)
                if (opened.isEmpty()) {
                    Toast.makeText(this, "Could not read shared files", Toast.LENGTH_SHORT).show()
                    finish()
                    return
                }
                wispCore.sendFiles(deviceId, opened)
            } else if (!payload.text.isNullOrEmpty()) {
                wispCore.sendText(deviceId, payload.text)
            }
            Toast.makeText(this, "Sending to $deviceName", Toast.LENGTH_SHORT).show()
        } catch (_: Throwable) {
            Toast.makeText(this, "Could not read shared files", Toast.LENGTH_SHORT).show()
        }
        finish()
    }

    private fun launchPairingWithPayload(payload: Payload) {
        val pairIntent = Intent(this, MainActivity::class.java).apply {
            action = MainActivity.ACTION_PAIR_AND_SHARE
            addFlags(
                Intent.FLAG_ACTIVITY_NEW_TASK or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP or
                    Intent.FLAG_GRANT_READ_URI_PERMISSION,
            )
            if (payload.uris.isNotEmpty()) {
                putParcelableArrayListExtra(MainActivity.EXTRA_SHARE_URIS, ArrayList(payload.uris))
                val clip = ClipData.newUri(contentResolver, "Shared files", payload.uris.first())
                for (i in 1 until payload.uris.size) {
                    clip.addItem(ClipData.Item(payload.uris[i]))
                }
                clipData = clip
            }
            if (!payload.text.isNullOrEmpty()) {
                putExtra(MainActivity.EXTRA_SHARE_TEXT, payload.text)
            }
        }
        startActivity(pairIntent)
    }

    private fun showPickerSheet(devices: List<Device>, payload: Payload) {
        enableEdgeToEdge()
        setContent {
            WispTheme {
                ShareDevicePickerSheet(
                    devices = devices,
                    subtitle = payload.summary,
                    onSelect = { device ->
                        lifecycleScope.launch {
                            val ok = withContext(Dispatchers.IO) {
                                runCatching {
                                    if (payload.uris.isNotEmpty()) {
                                        val opened = Core.openFilesFromUris(this@ShareActivity, payload.uris)
                                        if (opened.isEmpty()) return@runCatching false
                                        wispCore.sendFiles(device.id, opened)
                                    } else if (!payload.text.isNullOrEmpty()) {
                                        wispCore.sendText(device.id, payload.text)
                                    }
                                    true
                                }.getOrDefault(false)
                            }
                            Toast.makeText(
                                this@ShareActivity,
                                if (ok) "Sending to ${device.name}" else "Could not read shared files",
                                Toast.LENGTH_SHORT,
                            ).show()
                            finish()
                        }
                    },
                    onDismiss = { finish() },
                )
            }
        }
    }

    private fun extractPayload(intent: Intent?): Payload? {
        if (intent == null) return null
        val uris = LinkedHashSet<Uri>()
        when (intent.action) {
            Intent.ACTION_SEND -> {
                IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                    ?.let(uris::add)
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                    ?.forEach(uris::add)
            }
            else -> return null
        }
        intent.clipData?.let { clip ->
            for (i in 0 until clip.itemCount) {
                clip.getItemAt(i).uri?.let(uris::add)
            }
        }
        val text = intent.getStringExtra(Intent.EXTRA_TEXT)
        if (uris.isEmpty() && text.isNullOrEmpty()) return null
        return Payload(uris = uris.toList(), text = text)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ShareDevicePickerSheet(
    devices: List<Device>,
    subtitle: String,
    onSelect: (Device) -> Unit,
    onDismiss: () -> Unit,
) {
    val sheetState = rememberBottomSheetState(
        initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Expanded, SheetValue.Hidden),
    )
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 20.dp)
                .padding(bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = "Send to",
                style = MaterialTheme.typography.headlineSmall,
                modifier = Modifier.padding(horizontal = 4.dp),
            )
            if (subtitle.isNotBlank()) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(horizontal = 4.dp),
                )
            }
            devices.forEach { device ->
                DeviceTile(
                    device = device,
                    onClick = { onSelect(device) },
                )
            }
        }
    }
}
