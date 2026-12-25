package io.github.fariszr.wisp

import android.app.Activity
import android.app.ForegroundServiceStartNotAllowedException
import android.content.Context
import android.os.Build
import android.util.Log
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage
import org.unifiedpush.android.connector.data.ResolvedDistributor
import io.github.fariszr.wisp.engine.hasQueued
import io.github.fariszr.wisp.engine.wakeIsReadyNotice
import java.util.concurrent.atomic.AtomicReference

private const val TAG = "WispPush"

object Push {
    private val pendingEndpoint = AtomicReference<CompletableDeferred<Boolean>?>(null)

    suspend fun ensureRegistered(
        activity: Activity?,
        context: Context,
        core: Core,
        waitTimeoutMs: Long = 0L,
    ): Boolean {
        val appContext = context.applicationContext
        val (hasTarget, vapid) = try {
            core.withEngine("push-init") { wisp ->
                wisp.hasWakeTarget() to wisp.vapidPublicKey()
            }
        } catch (ce: CancellationException) {
            throw ce
        } catch (t: Throwable) {
            Log.w(TAG, "Could not query VAPID key", t)
            return false
        }

        val ackDistributor = UnifiedPush.getAckDistributor(appContext)
        if (hasTarget && ackDistributor != null) {
            // Re-register quietly in the background to keep the subscription fresh.
            try {
                UnifiedPush.register(appContext, messageForDistributor = "Wisp", vapid = vapid)
            } catch (_: Throwable) {
            }
            return true
        }

        val waiter = if (waitTimeoutMs > 0L) {
            CompletableDeferred<Boolean>().also { pendingEndpoint.set(it) }
        } else {
            null
        }

        val started = startRegistration(activity, appContext, vapid)
        if (!started) {
            waiter?.complete(false)
            return false
        }
        if (waiter == null) return true
        return withTimeoutOrNull(waitTimeoutMs) { waiter.await() } ?: false
    }

    suspend fun reregisterAfterKeyChange(context: Context, core: Core) {
        val appContext = context.applicationContext
        val previousDistributor = UnifiedPush.getSavedDistributor(appContext)
        // UnifiedPush.unregister removes the saved distributor from DBStore, so re-save it after.
        UnifiedPush.unregister(appContext)

        val vapid = runCatching {
            core.withEngine("push-rotate") { it.vapidPublicKey() }
        }.getOrElse {
            Log.w(TAG, "Could not fetch rotated VAPID key", it)
            return
        }

        val available = UnifiedPush.getDistributors(appContext)
        val distributor = when {
            previousDistributor != null && previousDistributor in available -> previousDistributor
            appContext.packageName in available -> appContext.packageName
            available.size == 1 -> available.first()
            else -> null
        }
        if (distributor != null) {
            UnifiedPush.saveDistributor(appContext, distributor)
            runCatching {
                UnifiedPush.register(appContext, messageForDistributor = "Wisp", vapid = vapid)
            }.onFailure { Log.w(TAG, "Re-register after key change failed", it) }
        }
    }

    internal fun notifyEndpointReady(success: Boolean) {
        pendingEndpoint.getAndSet(null)?.complete(success)
    }

    private suspend fun startRegistration(
        activity: Activity?,
        appContext: Context,
        vapid: String,
    ): Boolean {
        val ack = UnifiedPush.getAckDistributor(appContext)
        if (ack != null) {
            return runCatching {
                UnifiedPush.register(appContext, messageForDistributor = "Wisp", vapid = vapid)
                true
            }.getOrElse {
                Log.w(TAG, "register failed", it)
                false
            }
        }

        // Prefer the embedded FCM distributor when Play Services are present and no external
        // distributor has been chosen yet, or fall back to user-chosen UnifiedPush distributors.
        val distributors = UnifiedPush.getDistributors(appContext)
        val hasEmbeddedFcm = appContext.packageName in distributors
        val resolved = UnifiedPush.resolveDefaultDistributor(appContext)

        if (hasEmbeddedFcm && resolved !is ResolvedDistributor.Found) {
            UnifiedPush.saveDistributor(appContext, appContext.packageName)
            return runCatching {
                UnifiedPush.register(appContext, messageForDistributor = "Wisp", vapid = vapid)
                true
            }.getOrElse {
                Log.w(TAG, "register with embedded FCM failed", it)
                false
            }
        }

        if (activity != null) {
            return withContext(Dispatchers.Main) {
                val chosen = CompletableDeferred<Boolean>()
                UnifiedPush.tryUseCurrentOrDefaultDistributor(activity) { success ->
                    if (success) {
                        val ok = runCatching {
                            UnifiedPush.register(appContext, messageForDistributor = "Wisp", vapid = vapid)
                            true
                        }.getOrElse {
                            Log.w(TAG, "register failed", it)
                            false
                        }
                        chosen.complete(ok)
                    } else {
                        chosen.complete(false)
                    }
                }
                chosen.await()
            }
        }

        return when (resolved) {
            is ResolvedDistributor.Found -> {
                UnifiedPush.saveDistributor(appContext, resolved.packageName)
                runCatching {
                    UnifiedPush.register(appContext, messageForDistributor = "Wisp", vapid = vapid)
                    true
                }.getOrElse { false }
            }
            else -> false
        }
    }
}

class WispPushService : PushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val keys = endpoint.pubKeySet
        if (keys == null) {
            Log.w(TAG, "Received endpoint without Web Push keys")
            Push.notifyEndpointReady(false)
            return
        }
        Log.i(TAG, "New push endpoint received")
        wispCore.setWakeTargetFromPush(endpoint.url, keys.pubKey, keys.auth)
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val body = message.content
        Log.i(TAG, "Wake message received (decrypted=${message.decrypted}, bytes=${body.size})")
        if (wakeIsReadyNotice(body) && !hasQueued(Core.dataDir(this).absolutePath)) {
            Log.d(TAG, "Ignoring ready notice with empty queue")
            return
        }
        try {
            TransferService.startForWake(this, body)
        } catch (e: Exception) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                e is ForegroundServiceStartNotAllowedException
            ) {
                Log.w(TAG, "FGS start not allowed; falling back to expedited SyncWorker", e)
            } else {
                Log.w(TAG, "Could not start TransferService; falling back to expedited SyncWorker", e)
            }
            SyncWorker.enqueueWake(this, body)
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        Log.w(TAG, "Push registration failed: $reason")
        Push.notifyEndpointReady(false)
    }

    override fun onUnregistered(instance: String) {
        Log.i(TAG, "Push unregistered")
    }
}
