package io.github.fariszr.wisp.ui

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import io.github.fariszr.wisp.BuildConfig

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsSheet(
    deviceName: String,
    onRename: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val sheetState = rememberBottomSheetState(
        initialValue = SheetValue.Hidden,
        enabledValues = setOf(SheetValue.Expanded, SheetValue.Hidden),
    )
    var showRenameDialog by remember { mutableStateOf(false) }
    var showLicencesDialog by remember { mutableStateOf(false) }

    val batteryStatus = remember(context) { inspectBatteryStatus(context) }
    val vendorAutostart = remember(context) { resolveVendorAutostartIntent(context) }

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
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = "Settings",
                style = MaterialTheme.typography.headlineSmall,
                modifier = Modifier.padding(horizontal = 4.dp, vertical = 4.dp),
            )

            SettingsRow(
                title = "Device name",
                subtitle = deviceName,
                onClick = { showRenameDialog = true },
            )

            if (batteryStatus.needsAttention) {
                SettingsRow(
                    title = "Allow background activity",
                    subtitle = if (batteryStatus.backgroundRestricted) {
                        "Background activity is restricted. Paired devices may not wake this device."
                    } else {
                        "Battery optimisation is on. Allow unrestricted use for reliable wake-ups."
                    },
                    onClick = { openBatterySettings(context, batteryStatus.backgroundRestricted) },
                )
            } else {
                SettingsRow(
                    title = "Background activity",
                    subtitle = "Allowed",
                    onClick = { openBatterySettings(context, false) },
                )
            }

            if (vendorAutostart != null) {
                SettingsRow(
                    title = "Autostart",
                    subtitle = "Allow Wisp to wake in the background on this device",
                    onClick = {
                        try {
                            context.startActivity(vendorAutostart)
                        } catch (_: Throwable) {
                        }
                    },
                )
            }

            SettingsRow(
                title = "Open-source licences",
                subtitle = "Version ${BuildConfig.VERSION_NAME}",
                onClick = { showLicencesDialog = true },
            )
        }
    }

    if (showRenameDialog) {
        var draft by remember(deviceName) { mutableStateOf(deviceName) }
        AlertDialog(
            onDismissRequest = { showRenameDialog = false },
            title = { Text("Device name") },
            text = {
                OutlinedTextField(
                    value = draft,
                    onValueChange = { draft = it.take(60) },
                    singleLine = true,
                    label = { Text("Name") },
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        onRename(draft.trim())
                        showRenameDialog = false
                    },
                ) {
                    Text("Save")
                }
            },
            dismissButton = {
                TextButton(onClick = { showRenameDialog = false }) {
                    Text("Cancel")
                }
            },
        )
    }

    if (showLicencesDialog) {
        AlertDialog(
            onDismissRequest = { showLicencesDialog = false },
            title = { Text("Open-source licences") },
            text = {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    LicenceItem("iroh", "Apache-2.0 / MIT")
                    HorizontalDivider()
                    LicenceItem("UniFFI", "MPL-2.0")
                    HorizontalDivider()
                    LicenceItem("Java Native Access (JNA)", "Apache-2.0 / LGPL-2.1")
                    HorizontalDivider()
                    LicenceItem("UnifiedPush Android Connector & Embedded FCM Distributor", "Apache-2.0")
                    HorizontalDivider()
                    LicenceItem("ZXing", "Apache-2.0")
                    HorizontalDivider()
                    LicenceItem("AndroidX, Jetpack Compose & CameraX", "Apache-2.0")
                    HorizontalDivider()
                    LicenceItem("Kotlin & Kotlinx Coroutines", "Apache-2.0")
                }
            },
            confirmButton = {
                TextButton(onClick = { showLicencesDialog = false }) {
                    Text("Close")
                }
            },
        )
    }
}

@Composable
private fun SettingsRow(
    title: String,
    subtitle: String,
    onClick: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(20.dp),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(20.dp))
            .clickable(role = Role.Button, onClick = onClick),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 64.dp)
                .padding(horizontal = 18.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = title,
                    style = MaterialTheme.typography.titleMedium,
                )
                Spacer(modifier = Modifier.height(2.dp))
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

@Composable
private fun LicenceItem(name: String, licence: String) {
    Column {
        Text(text = name, style = MaterialTheme.typography.titleSmall)
        Text(
            text = licence,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

private data class BatteryStatus(
    val backgroundRestricted: Boolean,
    val ignoringOptimizations: Boolean,
) {
    val needsAttention: Boolean get() = backgroundRestricted || !ignoringOptimizations
}

private fun inspectBatteryStatus(context: Context): BatteryStatus {
    val am = context.getSystemService(ActivityManager::class.java)
    val pm = context.getSystemService(PowerManager::class.java)
    val restricted = am?.isBackgroundRestricted == true
    val ignoring = pm?.isIgnoringBatteryOptimizations(context.packageName) == true
    return BatteryStatus(restricted, ignoring)
}

private fun openBatterySettings(context: Context, restricted: Boolean) {
    val appDetails = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
        data = Uri.fromParts("package", context.packageName, null)
    }
    if (restricted) {
        try {
            context.startActivity(appDetails)
        } catch (_: Throwable) {
        }
        return
    }
    val batteryList = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
    if (batteryList.resolveActivity(context.packageManager) != null) {
        try {
            context.startActivity(batteryList)
        } catch (_: Throwable) {
        }
    } else {
        try {
            context.startActivity(appDetails)
        } catch (_: Throwable) {
        }
    }
}

private fun resolveVendorAutostartIntent(context: Context): Intent? {
    val brand = Build.MANUFACTURER.lowercase()
    val candidates = when {
        "xiaomi" in brand || "redmi" in brand || "poco" in brand -> listOf(
            ComponentName(
                "com.miui.securitycenter",
                "com.miui.permcenter.autostart.AutoStartManagementActivity",
            ),
        )
        "oppo" in brand || "realme" in brand || "oneplus" in brand -> listOf(
            ComponentName(
                "com.coloros.safecenter",
                "com.coloros.safecenter.permission.startup.StartupAppListActivity",
            ),
            ComponentName(
                "com.oplus.safecenter",
                "com.oplus.safecenter.startupapp.StartupAppListActivity",
            ),
            ComponentName(
                "com.oppo.safe",
                "com.oppo.safe.permission.startup.StartupAppListActivity",
            ),
        )
        "vivo" in brand || "iqoo" in brand -> listOf(
            ComponentName(
                "com.vivo.permissionmanager",
                "com.vivo.permissionmanager.activity.BgStartUpManagerActivity",
            ),
            ComponentName(
                "com.iqoo.secure",
                "com.iqoo.secure.ui.phoneoptimize.BgStartUpManager",
            ),
        )
        "huawei" in brand || "honor" in brand -> listOf(
            ComponentName(
                "com.huawei.systemmanager",
                "com.huawei.systemmanager.startupmgr.ui.StartupNormalAppListActivity",
            ),
            ComponentName(
                "com.huawei.systemmanager",
                "com.huawei.systemmanager.optimize.process.ProtectActivity",
            ),
            ComponentName(
                "com.hihonor.systemmanager",
                "com.hihonor.systemmanager.startupmgr.ui.StartupNormalAppListActivity",
            ),
        )
        else -> emptyList()
    }
    val pm = context.packageManager
    for (component in candidates) {
        val intent = Intent().setComponent(component)
        if (pm.resolveActivity(intent, 0) != null) {
            return intent
        }
    }
    return null
}
