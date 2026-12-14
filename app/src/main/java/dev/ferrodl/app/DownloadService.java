package dev.ferrodl.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * Vordergrund-Dienst, solange Downloads laufen: verhindert, dass Android die App
 * (und damit aria2c) im Hintergrund beendet. Zeigt Anzahl und Tempo in einer
 * Benachrichtigung. Gesteuert aus Rust ueber {@link #update}.
 */
public class DownloadService extends Service {
    private static final String CHANNEL = "downloads";
    private static final int ID = 1;
    private static volatile String text = "";

    /** Aus Rust: active > 0 startet/aktualisiert den Dienst, 0 beendet ihn. */
    public static void update(Context ctx, int active, String status) {
        Context app = ctx.getApplicationContext();
        Intent i = new Intent(app, DownloadService.class);
        if (active <= 0) {
            app.stopService(i);
            return;
        }
        text = status;
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                app.startForegroundService(i);
            } else {
                app.startService(i);
            }
        } catch (RuntimeException e) {
            // z.B. ForegroundServiceStartNotAllowedException, wenn die App im Hintergrund ist
            // und der Dienst noch nicht laeuft: dann eben ohne Dienst weiter.
            android.util.Log.w("FerroDL", "Dienst nicht gestartet: " + e);
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        Notification n = build();
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(ID, n);
        }
        // Nicht automatisch neu starten: ohne die App gibt es nichts zu steuern
        return START_NOT_STICKY;
    }

    /** Android 15+: dataSync-Dienste haben ein Tageslimit; dann sauber beenden. */
    public void onTimeout(int startId, int fgsType) {
        stopSelf();
    }

    private Notification build() {
        NotificationManager nm = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        if (Build.VERSION.SDK_INT >= 26 && nm.getNotificationChannel(CHANNEL) == null) {
            NotificationChannel c = new NotificationChannel(
                    CHANNEL, "Downloads", NotificationManager.IMPORTANCE_LOW);
            c.setShowBadge(false);
            nm.createNotificationChannel(c);
        }
        Intent open = new Intent(this, MainActivity.class);
        open.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent pi = PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE);
        Notification.Builder b = Build.VERSION.SDK_INT >= 26
                ? new Notification.Builder(this, CHANNEL)
                : new Notification.Builder(this);
        return b.setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle("FerroDL lädt herunter")
                .setContentText(text)
                .setContentIntent(pi)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .build();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
