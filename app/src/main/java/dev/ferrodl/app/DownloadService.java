package dev.ferrodl.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

/**
 * Vordergrund-Dienst, solange Downloads laufen: verhindert, dass Android die App
 * (und damit aria2c) im Hintergrund beendet. Zeigt Anzahl und Tempo in einer
 * Benachrichtigung. Gesteuert aus Rust ueber {@link #update}.
 */
public class DownloadService extends Service {
    private static final String CHANNEL = "downloads";
    private static final int ID = 1;
    private static final String RESULTS = "results";
    private static final int RESULT_ID = 2;
    /** Sicherheitsnetz: ohne Erneuerung aus Rust (jede Minute) endet die Wach-Sperre von selbst. */
    private static final long WAKE_MS = 5 * 60 * 1000;
    private static volatile String text = "";
    /** nur ein Stream, kein Download */
    private static volatile boolean stream;
    /** der laufende Stream wurde an eine andere App gegeben */
    private static volatile boolean external;
    /** eingebauter Player offen, aber nicht zu sehen (andere App, Bildschirm aus) */
    private static volatile boolean playerHidden;
    // letzte Meldung aus Rust
    private static int active;
    private static boolean awake;
    /** Start angefordert, aber noch nicht im Vordergrund: jetzt zu stoppen wuerde die App beenden */
    private static boolean starting;
    private static boolean stopWhenStarted;
    private static PowerManager.WakeLock wake;
    private static WifiManager.WifiLock wifi;

    /** CPU und WLAN bei ausgeschaltetem Display wach halten, solange etwas laedt. */
    private static synchronized void keepAwake(Context app, boolean on) {
        try {
            if (wake == null) {
                if (!on) return;
                PowerManager pm = (PowerManager) app.getSystemService(Context.POWER_SERVICE);
                wake = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "FerroDL:download");
                wake.setReferenceCounted(false);
                WifiManager wm = (WifiManager) app.getSystemService(Context.WIFI_SERVICE);
                wifi = wm.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "FerroDL:download");
                wifi.setReferenceCounted(false);
            }
            if (on) {
                wake.acquire(WAKE_MS);
                wifi.acquire();
            } else {
                if (wake.isHeld()) wake.release();
                if (wifi.isHeld()) wifi.release();
            }
        } catch (RuntimeException e) {
            android.util.Log.w("FerroDL", "Wach-Sperre: " + e);
        }
    }

    /** Meldung "fertig"/"fehlgeschlagen". Antippen oeffnet die Datei, ohne Datei die App. */
    static void notifyResult(Context app, String id, String title, String text, String path, boolean failed) {
        NotificationManager nm = (NotificationManager) app.getSystemService(NOTIFICATION_SERVICE);
        if (Build.VERSION.SDK_INT >= 26 && nm.getNotificationChannel(RESULTS) == null) {
            nm.createNotificationChannel(new NotificationChannel(
                    RESULTS, "Fertig und fehlgeschlagen", NotificationManager.IMPORTANCE_DEFAULT));
        }
        Intent open;
        if (path.isEmpty()) {
            open = new Intent(app, MainActivity.class);
            open.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        } else {
            open = new Intent(app, OpenActivity.class);
            open.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            open.putExtra(OpenActivity.PATH, path);
        }
        // eigene Aktion je Download, sonst teilen sich alle Meldungen einen PendingIntent
        open.setAction("dev.ferrodl.app.RESULT." + id);
        PendingIntent pi = PendingIntent.getActivity(app, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        Notification.Builder b = Build.VERSION.SDK_INT >= 26
                ? new Notification.Builder(app, RESULTS)
                : new Notification.Builder(app);
        nm.notify(id, RESULT_ID, b
                .setSmallIcon(failed ? android.R.drawable.stat_notify_error : android.R.drawable.stat_sys_download_done)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(new Notification.BigTextStyle().bigText(text))
                .setContentIntent(pi)
                .setAutoCancel(true)
                .build());
    }

    /**
     * Aus Rust: active > 0 startet/aktualisiert den Dienst, 0 beendet ihn; awake = Geraet wach halten.
     * onlyStream: es laeuft nur ein Stream.
     */
    public static synchronized void update(Context ctx, int count, boolean onlyStream, String status, boolean stayAwake) {
        active = count;
        stream = onlyStream;
        text = status;
        awake = stayAwake;
        apply(ctx.getApplicationContext());
    }

    /** Ein Stream geht gleich an den eingebauten Player oder an eine andere App */
    static synchronized void streamStarts(boolean toOtherApp) {
        external = toOtherApp;
        playerHidden = false;
    }

    /** Aus dem eingebauten Player. Muss sofort wirken: aus dem Hintergrund startet Android keinen Dienst mehr. */
    static synchronized void playerHidden(Context ctx, boolean hidden) {
        playerHidden = hidden;
        if (stream && !external) apply(ctx.getApplicationContext());
    }

    /**
     * Der sichtbare eingebaute Player (auch als Mini-Player) braucht keinen Dienst. Verdeckt oder in
     * einer anderen App holt er die Daten aus dem Hintergrund.
     */
    private static void apply(Context app) {
        boolean on = active > 0 && (!stream || external || playerHidden);
        keepAwake(app, on && awake);
        Intent i = new Intent(app, DownloadService.class);
        if (!on) {
            if (!starting) app.stopService(i);
            stopWhenStarted = starting;
            return;
        }
        stopWhenStarted = false;
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                app.startForegroundService(i);
                starting = true;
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
        synchronized (DownloadService.class) {
            starting = false;
            if (stopWhenStarted) stopSelf();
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
        boolean paused = stream && !external;
        Intent open = new Intent(this, paused ? PlayerActivity.class : MainActivity.class);
        open.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent pi = PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE);
        Notification.Builder b = Build.VERSION.SDK_INT >= 26
                ? new Notification.Builder(this, CHANNEL)
                : new Notification.Builder(this);
        // stat_sys_download ist animiert: nur fuer echte Downloads
        return b.setSmallIcon(stream ? R.drawable.player_play : android.R.drawable.stat_sys_download)
                .setContentTitle(paused ? "Video pausiert" : stream ? "Video läuft" : "FerroDL ist aktiv")
                .setContentText(paused ? "Antippen zum Weiterschauen" : text)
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
