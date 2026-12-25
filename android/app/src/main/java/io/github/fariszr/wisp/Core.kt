package io.github.fariszr.wisp

import android.content.Context
import android.media.MediaScannerConnection
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.provider.Settings
import android.util.Log
import android.webkit.MimeTypeMap
import io.github.fariszr.wisp.engine.Device
import io.github.fariszr.wisp.engine.DeviceKind
import io.github.fariszr.wisp.engine.Listener
import io.github.fariszr.wisp.engine.OpenFile
import io.github.fariszr.wisp.engine.Phase
import io.github.fariszr.wisp.engine.Transfer
import io.github.fariszr.wisp.engine.Wisp
import io.github.fariszr.wisp.engine.WispException
import io.github.fariszr.wisp.engine.needsSync
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Collections
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

private const val TAG = "WispCore"
private const val STOP_GRACE_MS = 1_500L
private const val DEVICE_CACHE_PREFS = "wisp_device_cache"
private const val KEY_DEVICES_JSON = "devices_json"

class Core(context: Context) {
    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    private val lifecycleDispatcher = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "wisp-engine-lifecycle").apply { isDaemon = true }
    }.asCoroutineDispatcher()
    private val lifecycleMutex = Mutex()

    private val leasesLock = Any()
    private val leases = LinkedHashSet<Lease>()
    private var pendingStopJob: Job? = null

    @Volatile
    private var engine: Wisp? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var networkNotifyJob: Job? = null

    private val pendingWork = AtomicInteger(0)
    private val notifiedFinals = Collections.synchronizedSet(HashSet<String>())

    private val _devices = MutableStateFlow(readDeviceCache(appContext))
    val devices: StateFlow<List<Device>> = _devices.asStateFlow()

    private val _transfers = MutableStateFlow<List<Transfer>>(emptyList())
    val transfers: StateFlow<List<Transfer>> = _transfers.asStateFlow()

    private val _name = MutableStateFlow(defaultDeviceName(appContext))
    val name: StateFlow<String> = _name.asStateFlow()

    private val _pairedEvents = MutableSharedFlow<Device>(extraBufferCapacity = 8)
    val pairedEvents: SharedFlow<Device> = _pairedEvents.asSharedFlow()

    val hasPendingWork: Boolean
        get() = pendingWork.get() > 0

    inner class Lease internal constructor(val tag: String) : AutoCloseable {
        private val closed = AtomicBoolean(false)

        override fun close() {
            if (closed.compareAndSet(false, true)) {
                release(this)
            }
        }
    }

    fun acquire(tag: String): Lease {
        val lease = Lease(tag)
        val shouldStart: Boolean
        synchronized(leasesLock) {
            pendingStopJob?.cancel()
            pendingStopJob = null
            leases.add(lease)
            shouldStart = leases.size == 1
        }
        if (shouldStart) {
            scope.launch(lifecycleDispatcher) {
                runCatching { ensureStartedLocked() }
                    .onFailure { Log.e(TAG, "Failed to start engine", it) }
            }
        }
        return lease
    }

    private fun release(lease: Lease) {
        synchronized(leasesLock) {
            leases.remove(lease)
            if (leases.isEmpty()) {
                pendingStopJob?.cancel()
                pendingStopJob = scope.launch {
                    delay(STOP_GRACE_MS)
                    stopIfUnused()
                }
            }
        }
    }

    private suspend fun stopIfUnused() {
        withContext(lifecycleDispatcher) {
            lifecycleMutex.withLock {
                val empty = synchronized(leasesLock) { leases.isEmpty() }
                if (!empty) return@withLock
                stopLocked()
            }
        }
    }

    suspend fun <T> withEngine(tag: String = "op", block: (Wisp) -> T): T {
        val lease = acquire(tag)
        return try {
            val wisp = withContext(lifecycleDispatcher) { ensureStartedLocked() }
            withContext(Dispatchers.IO) { block(wisp) }
        } finally {
            lease.close()
        }
    }

    private suspend fun ensureStartedLocked(): Wisp = lifecycleMutex.withLock {
        engine?.let { return it }

        ensureNativeInit(appContext)
        val data = dataDir(appContext).apply { mkdirs() }
        val downloads = downloadDir().apply { mkdirs() }

        acquireMulticastLock()
        registerNetworkCallback()

        val instance = try {
            Wisp.start(
                dataDir = data.absolutePath,
                downloadDir = downloads.absolutePath,
                defaultName = defaultDeviceName(appContext),
                kind = deviceKind(appContext),
                listener = engineListener,
            )
        } catch (t: Throwable) {
            unregisterNetworkCallback()
            releaseMulticastLock()
            throw t
        }
        engine = instance

        val currentDevices = runCatching { instance.devices() }.getOrDefault(emptyList())
        val currentTransfers = runCatching { instance.transfers().reversed() }.getOrDefault(emptyList())
        val currentName = runCatching { instance.name() }.getOrElse { defaultDeviceName(appContext) }

        publishDevices(currentDevices)
        _transfers.value = currentTransfers
        _name.value = currentName
        prunePartialMediaStore()
        instance
    }

    private fun stopLocked() {
        val current = engine ?: return
        engine = null
        networkNotifyJob?.cancel()
        networkNotifyJob = null
        unregisterNetworkCallback()
        releaseMulticastLock()

        runCatching { current.park() }
            .onFailure { Log.w(TAG, "park failed", it) }
        runCatching { current.stop() }
            .onFailure { Log.w(TAG, "stop failed", it) }
        runCatching { current.close() }
            .onFailure { Log.w(TAG, "close failed", it) }

        _devices.value = _devices.value.map { it.copy(connected = false) }
    }

    private fun publishDevices(list: List<Device>) {
        _devices.value = list
        Shortcuts.update(appContext, list)
        writeDeviceCacheIfChanged(appContext, list)
    }

    private val engineListener = object : Listener {
        override fun onDevicesChanged() {
            scope.launch(Dispatchers.IO) {
                val wisp = engine ?: return@launch
                val list = runCatching { wisp.devices() }.getOrNull() ?: return@launch
                publishDevices(list)
            }
        }

        override fun onPaired(device: Device) {
            scope.launch(Dispatchers.IO) {
                val wisp = engine
                if (wisp != null) {
                    val list = runCatching { wisp.devices() }.getOrNull()
                    if (list != null) {
                        publishDevices(list)
                    }
                }
                _pairedEvents.tryEmit(device)
            }
        }

        override fun onWakeKeyChanged() {
            scope.launch {
                Push.reregisterAfterKeyChange(appContext, this@Core)
            }
        }

        override fun onTransfer(transfer: Transfer) {
            upsertTransfer(transfer)
            handleTransferSideEffects(transfer)
        }
    }

    private fun upsertTransfer(transfer: Transfer) {
        val list = _transfers.value.toMutableList()
        val index = list.indexOfFirst { it.id == transfer.id }
        if (index >= 0) {
            list[index] = transfer
        } else {
            list.add(0, transfer)
        }
        _transfers.value = list
    }

    private fun handleTransferSideEffects(transfer: Transfer) {
        if (transfer.incoming && transfer.phase == Phase.ACTIVE && !TransferService.isRunning) {
            try {
                TransferService.start(appContext)
            } catch (_: Throwable) {
                // Foreground service start may not be permitted in background.
            }
        }
        when (transfer.phase) {
            Phase.DONE -> {
                if (!notifiedFinals.add("${transfer.id}:DONE")) return
                if (transfer.incoming) {
                    if (transfer.saved.isNotEmpty()) {
                        scanSavedPaths(transfer.saved)
                    }
                    Notifications.showReceived(appContext, transfer)
                } else {
                    Notifications.showSent(appContext, transfer)
                }
            }
            Phase.FAILED -> {
                if (!notifiedFinals.add("${transfer.id}:FAILED")) return
                Notifications.showFailed(appContext, transfer)
            }
            Phase.CANCELLED -> {
                Notifications.cancelWaiting(appContext, transfer.id)
                if (transfer.incoming) {
                    prunePartialMediaStore()
                }
            }
            else -> Unit
        }
    }

    private fun scanSavedPaths(saved: List<String>) {
        val paths = ArrayList<String>()
        fun collect(file: File) {
            if (file.isDirectory) {
                file.listFiles()?.forEach(::collect)
            } else if (file.exists()) {
                paths.add(file.absolutePath)
            }
        }
        saved.forEach { collect(File(it)) }
        val partialDir = File(downloadDir(), ".wisp-partial")
        if (!partialDir.exists()) {
            paths.add(partialDir.absolutePath)
        }
        if (paths.isNotEmpty()) {
            MediaScannerConnection.scanFile(appContext, paths.toTypedArray(), null, null)
        }
    }

    private fun prunePartialMediaStore() {
        val partialDir = File(downloadDir(), ".wisp-partial")
        if (!partialDir.exists()) {
            MediaScannerConnection.scanFile(
                appContext,
                arrayOf(partialDir.absolutePath),
                null,
                null,
            )
        }
    }

    fun sendFiles(deviceId: String, files: List<OpenFile>, deviceName: String? = null) {
        if (files.isEmpty()) return
        val targetName = deviceName ?: cachedDeviceName(deviceId)
        Shortcuts.reportUsed(appContext, deviceId)
        pendingWork.incrementAndGet()
        runCatching { TransferService.start(appContext) }
            .onFailure { Log.w(TAG, "Could not start TransferService for sendFiles", it) }

        scope.launch {
            var handedOff = false
            try {
                withEngine("sendFiles") { wisp ->
                    handedOff = true
                    wisp.sendFiles(deviceId, files)
                    _transfers.value = runCatching { wisp.transfers().reversed() }
                        .getOrDefault(_transfers.value)
                }
            } catch (t: Throwable) {
                Log.e(TAG, "sendFiles failed", t)
                if (!handedOff) {
                    closeOpenFiles(files)
                }
                Notifications.showSendFailed(appContext, targetName, readableError(t))
            } finally {
                pendingWork.decrementAndGet()
            }
        }
    }

    fun sendText(deviceId: String, text: String, deviceName: String? = null) {
        if (text.isEmpty()) return
        val targetName = deviceName ?: cachedDeviceName(deviceId)
        Shortcuts.reportUsed(appContext, deviceId)
        pendingWork.incrementAndGet()
        runCatching { TransferService.start(appContext) }
            .onFailure { Log.w(TAG, "Could not start TransferService for sendText", it) }

        scope.launch {
            try {
                withEngine("sendText") { wisp ->
                    wisp.sendText(deviceId, text)
                    _transfers.value = runCatching { wisp.transfers().reversed() }
                        .getOrDefault(_transfers.value)
                }
            } catch (t: Throwable) {
                Log.e(TAG, "sendText failed", t)
                Notifications.showSendFailed(appContext, targetName, readableError(t))
            } finally {
                pendingWork.decrementAndGet()
            }
        }
    }

    fun handleWakeAsync(body: ByteArray) {
        pendingWork.incrementAndGet()
        scope.launch {
            try {
                withEngine("wake") { wisp ->
                    wisp.handleWake(body)
                }
            } catch (t: Throwable) {
                Log.w(TAG, "handleWake failed", t)
            } finally {
                pendingWork.decrementAndGet()
            }
        }
    }

    suspend fun handleWakeNow(body: ByteArray) {
        pendingWork.incrementAndGet()
        try {
            withEngine("wake-worker") { wisp ->
                wisp.handleWake(body)
            }
        } finally {
            pendingWork.decrementAndGet()
        }
    }

    fun setWakeTargetFromPush(url: String, p256dh: String, auth: String) {
        scope.launch {
            try {
                withEngine("wake-target") { wisp ->
                    wisp.setWakeTarget(url, p256dh.trimEnd('='), auth.trimEnd('='))
                }
                Push.notifyEndpointReady(true)
                val idle = synchronized(leasesLock) { leases.isEmpty() }
                if (idle && needsSync(dataDir(appContext).absolutePath)) {
                    SyncWorker.enqueue(appContext)
                }
            } catch (t: Throwable) {
                Log.e(TAG, "setWakeTarget failed", t)
                Push.notifyEndpointReady(false)
            }
        }
    }

    suspend fun setDeviceName(newName: String) {
        val updated = withEngine("setName") { wisp ->
            wisp.setName(newName)
            wisp.name()
        }
        _name.value = updated
    }

    suspend fun probe() {
        withEngine("probe") { it.probe() }
    }

    suspend fun syncNow() {
        withEngine("sync") { it.sync() }
    }

    suspend fun startPairing(): String = withEngine("startPairing") { it.startPairing() }

    fun stopPairingAsync() {
        scope.launch(Dispatchers.IO) {
            try {
                engine?.stopPairing()
            } catch (_: Throwable) {
            }
        }
    }

    suspend fun pair(link: String): Device = withEngine("pair") { it.pair(link) }

    suspend fun unpair(deviceId: String) {
        withEngine("unpair") { wisp ->
            wisp.unpair(deviceId)
            publishDevices(wisp.devices())
        }
    }

    fun cancelTransfer(transferId: String) {
        scope.launch(Dispatchers.IO) {
            try {
                engine?.cancel(transferId)
            } catch (_: Throwable) {
            }
        }
    }

    fun cancelFromNotification(transferId: String, onDone: () -> Unit) {
        scope.launch {
            try {
                if (transferId.isEmpty()) {
                    val wisp = engine
                    if (wisp != null) {
                        withContext(Dispatchers.IO) {
                            wisp.transfers()
                                .filter { !it.phase.isFinal() }
                                .forEach { wisp.cancel(it.id) }
                        }
                    }
                } else {
                    Notifications.cancelWaiting(appContext, transferId)
                    val running = engine
                    if (running != null) {
                        withContext(Dispatchers.IO) { running.cancel(transferId) }
                    } else {
                        // Start briefly so queued transfer is removed from state.json and spool.
                        withEngine("cancel-queued") { wisp ->
                            wisp.cancel(transferId)
                            val deadline = System.currentTimeMillis() + 1_500L
                            while (System.currentTimeMillis() < deadline) {
                                val t = wisp.transfers().firstOrNull { it.id == transferId }
                                if (t == null || t.phase.isFinal()) break
                                Thread.sleep(100)
                            }
                        }
                    }
                }
            } catch (t: Throwable) {
                Log.w(TAG, "cancelFromNotification failed", t)
            } finally {
                onDone()
            }
        }
    }

    fun clearFinished() {
        scope.launch(Dispatchers.IO) {
            val wisp = engine ?: return@launch
            try {
                wisp.clearFinished()
                _transfers.value = wisp.transfers().reversed()
            } catch (_: Throwable) {
            }
        }
    }

    suspend fun isBusyNow(): Boolean {
        if (pendingWork.get() > 0) return true
        val current = engine ?: return false
        return withContext(Dispatchers.IO) {
            runCatching { current.isBusy() }.getOrDefault(false)
        }
    }

    suspend fun parkNow() {
        val current = engine ?: return
        withContext(Dispatchers.IO) {
            runCatching { current.park() }
                .onFailure { Log.w(TAG, "parkNow failed", it) }
        }
    }

    fun cachedDevices(): List<Device> {
        val live = _devices.value
        if (live.isNotEmpty() || engine != null) return live
        return readDeviceCache(appContext)
    }

    fun cachedDeviceName(deviceId: String): String {
        _devices.value.firstOrNull { it.id == deviceId }?.name?.let { return it }
        readDeviceCache(appContext).firstOrNull { it.id == deviceId }?.name?.let { return it }
        Shortcuts.cachedDeviceName(appContext, deviceId)?.let { return it }
        return "device"
    }

    private fun acquireMulticastLock() {
        runCatching {
            val wifi = appContext.getSystemService(WifiManager::class.java) ?: return
            multicastLock = wifi.createMulticastLock("wisp-mdns").apply {
                setReferenceCounted(false)
                acquire()
            }
        }.onFailure { Log.w(TAG, "Could not acquire MulticastLock", it) }
    }

    private fun releaseMulticastLock() {
        try {
            multicastLock?.let { if (it.isHeld) it.release() }
        } catch (_: Throwable) {
        }
        multicastLock = null
    }

    private fun registerNetworkCallback() {
        runCatching {
            val cm = appContext.getSystemService(ConnectivityManager::class.java) ?: return
            val seenInitial = AtomicBoolean(false)
            val callback = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    if (seenInitial.compareAndSet(false, true)) return
                    scheduleNetworkChanged()
                }

                override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                    if (!seenInitial.get()) return
                    scheduleNetworkChanged()
                }

                override fun onLost(network: Network) {
                    scheduleNetworkChanged()
                }
            }
            cm.registerDefaultNetworkCallback(callback)
            networkCallback = callback
        }.onFailure { Log.w(TAG, "Could not register NetworkCallback", it) }
    }

    private fun unregisterNetworkCallback() {
        val cb = networkCallback ?: return
        networkCallback = null
        try {
            val cm = appContext.getSystemService(ConnectivityManager::class.java)
            cm?.unregisterNetworkCallback(cb)
        } catch (_: Throwable) {
        }
    }

    private fun scheduleNetworkChanged() {
        networkNotifyJob?.cancel()
        networkNotifyJob = scope.launch(Dispatchers.IO) {
            delay(250L)
            val current = engine ?: return@launch
            runCatching { current.networkChanged() }
                .onFailure { Log.w(TAG, "networkChanged failed", it) }
        }
    }

    companion object {
        private val nativeInitialized = AtomicBoolean(false)

        fun ensureNativeInit(context: Context) {
            if (nativeInitialized.compareAndSet(false, true)) {
                Native.init(context.applicationContext)
            }
        }

        fun dataDir(context: Context): File = File(context.applicationContext.filesDir, "wisp")

        fun downloadDir(): File = File(
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
            "Wisp",
        )

        fun defaultDeviceName(context: Context): String {
            val global = runCatching {
                Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
            }.getOrNull()
            return global?.takeIf { it.isNotBlank() } ?: Build.MODEL
        }

        fun deviceKind(context: Context): DeviceKind {
            return if (context.resources.configuration.smallestScreenWidthDp >= 600) {
                DeviceKind.TABLET
            } else {
                DeviceKind.PHONE
            }
        }

        /**
         * Rejects file:// URIs and content URIs belonging to this app so an external caller
         * cannot make our exported ShareActivity read private app files such as identity.key.
         */
        fun isAllowedExternalUri(context: Context, uri: Uri): Boolean {
            if (!"content".equals(uri.scheme, ignoreCase = true)) return false
            val authority = uri.authority?.takeIf { it.isNotBlank() } ?: return false
            val ownPackage = context.applicationContext.packageName
            if (authority.equals("$ownPackage.fileprovider", ignoreCase = true)) return false
            val provider = runCatching {
                context.packageManager.resolveContentProvider(authority, 0)
            }.getOrNull()
            if (provider?.packageName == ownPackage) return false
            return true
        }

        fun readDeviceCache(context: Context): List<Device> {
            val prefs = context.applicationContext
                .getSharedPreferences(DEVICE_CACHE_PREFS, Context.MODE_PRIVATE)
            val raw = prefs.getString(KEY_DEVICES_JSON, null)
            if (raw == null) {
                // Fallback for existing installs before the cache preference was written.
                return Shortcuts.cachedDevices(context)
            }
            return runCatching {
                val arr = JSONArray(raw)
                buildList(arr.length()) {
                    for (i in 0 until arr.length()) {
                        val obj = arr.getJSONObject(i)
                        val kind = runCatching { DeviceKind.valueOf(obj.getString("kind")) }
                            .getOrDefault(DeviceKind.PHONE)
                        add(
                            Device(
                                id = obj.getString("id"),
                                name = obj.getString("name"),
                                kind = kind,
                                connected = false,
                            )
                        )
                    }
                }
            }.getOrDefault(emptyList())
        }

        private fun writeDeviceCacheIfChanged(context: Context, devices: List<Device>) {
            val arr = JSONArray()
            for (device in devices) {
                arr.put(
                    JSONObject().apply {
                        put("id", device.id)
                        put("name", device.name)
                        put("kind", device.kind.name)
                    }
                )
            }
            val encoded = arr.toString()
            val prefs = context.applicationContext
                .getSharedPreferences(DEVICE_CACHE_PREFS, Context.MODE_PRIVATE)
            if (prefs.getString(KEY_DEVICES_JSON, null) != encoded) {
                prefs.edit().putString(KEY_DEVICES_JSON, encoded).apply()
            }
        }

        fun openFilesFromUris(context: Context, uris: List<Uri>): List<OpenFile> {
            val resolver = context.contentResolver
            val opened = ArrayList<OpenFile>(uris.size)
            try {
                for (uri in uris) {
                    val pfd = resolver.openFileDescriptor(uri, "r") ?: continue
                    val name = queryDisplayName(context, uri)
                    opened.add(OpenFile(fd = pfd.detachFd(), name = name))
                }
                return opened
            } catch (t: Throwable) {
                closeOpenFiles(opened)
                throw t
            }
        }

        fun closeOpenFiles(files: List<OpenFile>) {
            for (file in files) {
                try {
                    ParcelFileDescriptor.adoptFd(file.fd).close()
                } catch (_: Throwable) {
                }
            }
        }

        fun readableError(t: Throwable): String = when (t) {
            is WispException -> t.message?.takeIf { it.isNotBlank() } ?: "Transfer failed"
            is SecurityException, is java.io.IOException -> "Could not read the selected file"
            else -> "Could not start transfer"
        }

        private fun queryDisplayName(context: Context, uri: Uri): String {
            val resolver = context.contentResolver
            try {
                resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                    ?.use { cursor ->
                        if (cursor.moveToFirst()) {
                            val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                            if (idx >= 0) {
                                val value = cursor.getString(idx)
                                if (!value.isNullOrBlank()) return value
                            }
                        }
                    }
            } catch (_: Throwable) {
            }
            val segment = uri.lastPathSegment?.substringAfterLast('/')?.takeIf { it.isNotBlank() }
            if (segment != null && '.' in segment) return segment
            val mime = runCatching { resolver.getType(uri) }.getOrNull()
            val ext = mime?.let { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) }
            val base = segment ?: "file"
            return if (!ext.isNullOrBlank()) "$base.$ext" else base
        }
    }
}

fun Phase.isFinal(): Boolean =
    this == Phase.DONE || this == Phase.FAILED || this == Phase.CANCELLED
