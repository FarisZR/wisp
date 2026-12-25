package io.github.fariszr.wisp

import android.content.Context
import android.content.pm.ServiceInfo
import android.util.Base64
import android.util.Log
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import io.github.fariszr.wisp.engine.needsSync
import kotlinx.coroutines.delay
import java.util.concurrent.TimeUnit

private const val TAG = "SyncWorker"
private const val SYNC_WORK_NAME = "wisp-sync"
private const val WAKE_WORK_NAME = "wisp-wake"
private const val KEY_WAKE_BODY = "wake_body"
private const val MAX_RUN_MS = 8 * 60 * 1000L

class SyncWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    override suspend fun getForegroundInfo(): ForegroundInfo {
        val notification = Notifications.buildOngoing(
            applicationContext,
            applicationContext.wispCore.transfers.value,
        )
        return ForegroundInfo(
            Notifications.ONGOING_ID,
            notification,
            ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
        )
    }

    override suspend fun doWork(): Result {
        val dataDir = Core.dataDir(applicationContext).absolutePath
        val wakeBytes = inputData.getString(KEY_WAKE_BODY)?.let {
            runCatching { Base64.decode(it, Base64.NO_WRAP) }.getOrNull()
        }

        if (wakeBytes == null && !needsSync(dataDir)) {
            return Result.success()
        }

        val core = applicationContext.wispCore
        val lease = core.acquire("SyncWorker")
        try {
            if (wakeBytes != null) {
                runCatching { core.handleWakeNow(wakeBytes) }
                    .onFailure { Log.w(TAG, "Wake handling failed in worker", it) }
            }
            if (needsSync(dataDir)) {
                runCatching { core.syncNow() }
                    .onFailure { Log.w(TAG, "sync failed in worker", it) }
            }

            val deadline = System.currentTimeMillis() + MAX_RUN_MS
            delay(1_000L)
            while (!isStopped && System.currentTimeMillis() < deadline) {
                if (!core.hasPendingWork && !core.isBusyNow()) break
                delay(1_000L)
            }
        } finally {
            core.parkNow()
            lease.close()
        }

        return if (needsSync(dataDir)) {
            Result.retry()
        } else {
            Result.success()
        }
    }

    companion object {
        fun enqueue(context: Context) {
            val constraints = Constraints.Builder()
                .setRequiredNetworkType(NetworkType.CONNECTED)
                .build()
            val request = OneTimeWorkRequestBuilder<SyncWorker>()
                .setConstraints(constraints)
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30L, TimeUnit.SECONDS)
                .build()
            WorkManager.getInstance(context.applicationContext).enqueueUniqueWork(
                SYNC_WORK_NAME,
                ExistingWorkPolicy.KEEP,
                request,
            )
        }

        fun enqueueWake(context: Context, body: ByteArray) {
            val encoded = Base64.encodeToString(body, Base64.NO_WRAP)
            val request = OneTimeWorkRequestBuilder<SyncWorker>()
                .setInputData(Data.Builder().putString(KEY_WAKE_BODY, encoded).build())
                .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                .build()
            WorkManager.getInstance(context.applicationContext).enqueueUniqueWork(
                WAKE_WORK_NAME,
                ExistingWorkPolicy.APPEND_OR_REPLACE,
                request,
            )
        }
    }
}
