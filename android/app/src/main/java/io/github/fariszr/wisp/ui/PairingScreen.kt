package io.github.fariszr.wisp.ui

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.compose.CameraXViewfinder
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.core.SurfaceRequest
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.compose.animation.AnimatedContent
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.sizeIn
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LoadingIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import io.github.fariszr.wisp.Core
import io.github.fariszr.wisp.Push
import io.github.fariszr.wisp.R
import io.github.fariszr.wisp.engine.Device
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

@OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun PairingScreen(
    core: Core,
    activity: Activity?,
    onPairedDone: (Device) -> Unit,
    onClose: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var pairLink by remember { mutableStateOf<String?>(null) }
    var linkError by remember { mutableStateOf<String?>(null) }
    var scanning by remember { mutableStateOf(false) }
    var cameraDenied by remember { mutableStateOf(false) }
    var showPasteDialog by remember { mutableStateOf(false) }
    var pairingInProgress by remember { mutableStateOf(false) }
    var pairError by remember { mutableStateOf<String?>(null) }
    var pairedDevice by remember { mutableStateOf<Device?>(null) }

    BackHandler(enabled = true) {
        if (scanning) {
            scanning = false
        } else if (!pairingInProgress && pairedDevice == null) {
            onClose()
        }
    }

    DisposableEffect(core) {
        onDispose {
            core.stopPairingAsync()
        }
    }

    LaunchedEffect(core) {
        // Wait briefly for push registration so the peer receives our wake target during pairing.
        Push.ensureRegistered(activity, context, core, waitTimeoutMs = 3_500L)
        runCatching { core.startPairing() }
            .onSuccess { pairLink = it }
            .onFailure { linkError = it.message ?: "Could not create a pairing code" }
    }

    // Celebrate if the other device scans our QR code first.
    LaunchedEffect(core) {
        val device = core.pairedEvents.first()
        if (pairedDevice == null) {
            scanning = false
            pairingInProgress = false
            pairedDevice = device
        }
    }

    LaunchedEffect(pairedDevice?.id) {
        val device = pairedDevice ?: return@LaunchedEffect
        delay(1_200L)
        onPairedDone(device)
    }

    fun submitLink(raw: String) {
        val trimmed = raw.trim()
        if (trimmed.isEmpty() || pairingInProgress || pairedDevice != null) return
        scanning = false
        pairError = null
        pairingInProgress = true
        scope.launch {
            runCatching { core.pair(trimmed) }
                .onSuccess { device ->
                    pairingInProgress = false
                    pairedDevice = device
                }
                .onFailure { err ->
                    pairingInProgress = false
                    pairError = err.message ?: "Could not pair"
                }
        }
    }

    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (granted) {
            cameraDenied = false
            pairError = null
            scanning = true
        } else {
            cameraDenied = true
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(if (scanning) "Scan code" else "Add device") },
                navigationIcon = {
                    IconButton(
                        onClick = {
                            if (scanning) scanning = false else onClose()
                        },
                    ) {
                        Icon(
                            painter = painterResource(R.drawable.ic_arrow_back),
                            contentDescription = "Back",
                        )
                    }
                },
            )
        },
    ) { innerPadding ->
        AnimatedContent(
            targetState = when {
                pairedDevice != null -> PairingViewState.Paired
                pairingInProgress -> PairingViewState.Pairing
                scanning -> PairingViewState.Scanning
                else -> PairingViewState.ShowCode
            },
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
            label = "pairing-state",
        ) { state ->
            when (state) {
                PairingViewState.Paired -> {
                    val device = pairedDevice
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(24.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(16.dp),
                        ) {
                            Surface(
                                shape = CircleShape,
                                color = MaterialTheme.colorScheme.primaryContainer,
                                modifier = Modifier.size(72.dp),
                            ) {
                                Box(contentAlignment = Alignment.Center) {
                                    Icon(
                                        painter = painterResource(R.drawable.ic_check),
                                        contentDescription = null,
                                        tint = MaterialTheme.colorScheme.onPrimaryContainer,
                                        modifier = Modifier.size(36.dp),
                                    )
                                }
                            }
                            Text(
                                text = "Paired with ${device?.name.orEmpty()}",
                                style = MaterialTheme.typography.headlineSmall,
                                textAlign = TextAlign.Center,
                            )
                        }
                    }
                }

                PairingViewState.Pairing -> {
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(24.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(16.dp),
                        ) {
                            LoadingIndicator()
                            Text(
                                text = "Pairing",
                                style = MaterialTheme.typography.titleMedium,
                            )
                        }
                    }
                }

                PairingViewState.Scanning -> {
                    QrScannerView(
                        onCodeScanned = { code -> submitLink(code) },
                        onPasteClick = {
                            scanning = false
                            showPasteDialog = true
                        },
                    )
                }

                PairingViewState.ShowCode -> {
                    val qrBitmap = remember(pairLink) {
                        pairLink?.let { QrCode.render(it, 640) }
                    }

                    @Composable
                    fun QrCard(modifier: Modifier = Modifier) {
                        Surface(
                            shape = RoundedCornerShape(28.dp),
                            color = MaterialTheme.colorScheme.surfaceContainerHigh,
                            modifier = modifier,
                        ) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(20.dp),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(14.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .sizeIn(maxWidth = 240.dp, maxHeight = 240.dp)
                                        .fillMaxWidth()
                                        .aspectRatio(1f)
                                        .clip(RoundedCornerShape(20.dp))
                                        .background(Color.White)
                                        .semantics { contentDescription = "Pairing QR code" },
                                    contentAlignment = Alignment.Center,
                                ) {
                                    when {
                                        qrBitmap != null -> {
                                            Image(
                                                bitmap = qrBitmap.asImageBitmap(),
                                                contentDescription = "Pairing QR code",
                                                modifier = Modifier
                                                    .fillMaxSize()
                                                    .padding(14.dp),
                                            )
                                        }
                                        linkError != null -> {
                                            Text(
                                                text = linkError.orEmpty(),
                                                style = MaterialTheme.typography.bodyMedium,
                                                color = Color.Black,
                                                textAlign = TextAlign.Center,
                                                modifier = Modifier.padding(16.dp),
                                            )
                                        }
                                        else -> {
                                            LoadingIndicator()
                                        }
                                    }
                                }

                                Text(
                                    text = "Scan this code from your other device",
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    textAlign = TextAlign.Center,
                                )

                                if (pairLink != null) {
                                    FilledTonalButton(
                                        onClick = { copyToClipboard(context, pairLink!!) },
                                        modifier = Modifier.height(48.dp),
                                    ) {
                                        Icon(
                                            painter = painterResource(R.drawable.ic_copy),
                                            contentDescription = null,
                                            modifier = Modifier.size(18.dp),
                                        )
                                        Spacer(Modifier.width(8.dp))
                                        Text("Copy link")
                                    }
                                }
                            }
                        }
                    }

                    @Composable
                    fun PairingActions(modifier: Modifier = Modifier) {
                        Column(
                            modifier = modifier,
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            if (pairError != null) {
                                Surface(
                                    shape = RoundedCornerShape(16.dp),
                                    color = MaterialTheme.colorScheme.errorContainer,
                                    modifier = Modifier.fillMaxWidth(),
                                ) {
                                    Text(
                                        text = pairError.orEmpty(),
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = MaterialTheme.colorScheme.onErrorContainer,
                                        modifier = Modifier.padding(16.dp),
                                    )
                                }
                            }

                            if (cameraDenied) {
                                Text(
                                    text = "Camera permission is needed to scan a code.",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    textAlign = TextAlign.Center,
                                )
                            }

                            Button(
                                onClick = {
                                    val granted = ContextCompat.checkSelfPermission(
                                        context,
                                        Manifest.permission.CAMERA,
                                    ) == PackageManager.PERMISSION_GRANTED
                                    if (granted) {
                                        pairError = null
                                        scanning = true
                                    } else {
                                        cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
                                    }
                                },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(52.dp),
                            ) {
                                Icon(
                                    painter = painterResource(R.drawable.ic_qr_scanner),
                                    contentDescription = null,
                                    modifier = Modifier.size(20.dp),
                                )
                                Spacer(Modifier.width(10.dp))
                                Text("Scan code")
                            }

                            OutlinedButton(
                                onClick = {
                                    pairError = null
                                    showPasteDialog = true
                                },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(52.dp),
                            ) {
                                Icon(
                                    painter = painterResource(R.drawable.ic_paste),
                                    contentDescription = null,
                                    modifier = Modifier.size(20.dp),
                                )
                                Spacer(Modifier.width(10.dp))
                                Text("Paste link")
                            }
                        }
                    }

                    BoxWithConstraints(
                        modifier = Modifier.fillMaxSize(),
                        contentAlignment = Alignment.Center,
                    ) {
                        val wide = maxWidth >= 600.dp
                        if (wide) {
                            Row(
                                modifier = Modifier
                                    .widthIn(max = 760.dp)
                                    .fillMaxWidth()
                                    .verticalScroll(rememberScrollState())
                                    .padding(horizontal = 32.dp, vertical = 20.dp),
                                horizontalArrangement = Arrangement.spacedBy(32.dp, Alignment.CenterHorizontally),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                QrCard(
                                    modifier = Modifier
                                        .widthIn(max = 320.dp)
                                        .weight(1f),
                                )
                                PairingActions(
                                    modifier = Modifier
                                        .widthIn(max = 320.dp)
                                        .weight(1f),
                                )
                            }
                        } else {
                            Column(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .verticalScroll(rememberScrollState())
                                    .padding(horizontal = 24.dp, vertical = 16.dp),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(20.dp),
                            ) {
                                QrCard(
                                    modifier = Modifier
                                        .widthIn(max = 340.dp)
                                        .fillMaxWidth(),
                                )
                                PairingActions(
                                    modifier = Modifier
                                        .widthIn(max = 340.dp)
                                        .fillMaxWidth(),
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    if (showPasteDialog) {
        val initialClip = remember {
            readClipboardText(context)?.trim()?.takeIf { it.startsWith("wisp://pair/") }.orEmpty()
        }
        var linkDraft by remember { mutableStateOf(initialClip) }

        AlertDialog(
            onDismissRequest = { showPasteDialog = false },
            title = { Text("Paste pairing link") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = linkDraft,
                        onValueChange = { linkDraft = it },
                        placeholder = { Text("wisp://pair/...") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    if (linkDraft.isEmpty()) {
                        Row(horizontalArrangement = Arrangement.End, modifier = Modifier.fillMaxWidth()) {
                            TextButton(
                                onClick = {
                                    readClipboardText(context)?.let { linkDraft = it.trim() }
                                },
                            ) {
                                Text("Paste from clipboard")
                            }
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(
                    enabled = linkDraft.trim().isNotEmpty(),
                    onClick = {
                        showPasteDialog = false
                        submitLink(linkDraft)
                    },
                ) {
                    Text("Pair")
                }
            },
            dismissButton = {
                TextButton(onClick = { showPasteDialog = false }) {
                    Text("Cancel")
                }
            },
        )
    }
}

private enum class PairingViewState {
    ShowCode,
    Scanning,
    Pairing,
    Paired,
}

@Composable
private fun QrScannerView(
    onCodeScanned: (String) -> Unit,
    onPasteClick: () -> Unit,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    var surfaceRequest by remember { mutableStateOf<SurfaceRequest?>(null) }
    val matched = remember { AtomicBoolean(false) }
    val mainExecutor = remember(context) { ContextCompat.getMainExecutor(context) }

    LaunchedEffect(lifecycleOwner) {
        val provider = withContext(Dispatchers.IO) {
            ProcessCameraProvider.getInstance(context).get()
        }
        val preview = Preview.Builder().build().apply {
            setSurfaceProvider { request -> surfaceRequest = request }
        }
        val analyzerExecutor = Executors.newSingleThreadExecutor()
        val decoder = QrCode.Decoder()
        val analysis = ImageAnalysis.Builder()
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .build()
            .apply {
                setAnalyzer(analyzerExecutor) { image ->
                    try {
                        if (!matched.get()) {
                            val text = decoder.decode(image)?.trim()
                            if (text != null && text.startsWith("wisp://pair/") &&
                                matched.compareAndSet(false, true)
                            ) {
                                mainExecutor.execute { onCodeScanned(text) }
                            }
                        }
                    } finally {
                        image.close()
                    }
                }
            }
        try {
            provider.unbindAll()
            provider.bindToLifecycle(
                lifecycleOwner,
                CameraSelector.DEFAULT_BACK_CAMERA,
                preview,
                analysis,
            )
            kotlinx.coroutines.awaitCancellation()
        } finally {
            provider.unbindAll()
            analyzerExecutor.shutdown()
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(20.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .clip(RoundedCornerShape(28.dp))
                .background(Color.Black),
            contentAlignment = Alignment.Center,
        ) {
            surfaceRequest?.let { request ->
                CameraXViewfinder(
                    surfaceRequest = request,
                    modifier = Modifier.fillMaxSize(),
                )
            }
        }
        Text(
            text = "Point the camera at the pairing QR code",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        OutlinedButton(
            onClick = onPasteClick,
            modifier = Modifier.height(48.dp),
        ) {
            Text("Paste link instead")
        }
    }
}
