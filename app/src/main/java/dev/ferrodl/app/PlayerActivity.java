package dev.ferrodl.app;

import android.app.Activity;
import android.app.PendingIntent;
import android.app.PictureInPictureParams;
import android.app.RemoteAction;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.drawable.ClipDrawable;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.Icon;
import android.graphics.drawable.LayerDrawable;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.provider.Settings;
import android.text.format.DateFormat;
import android.util.Base64;
import android.util.Rational;
import android.view.GestureDetector;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.SeekBar;
import android.widget.TextView;
import dev.jdtech.mpv.MPVLib;
import java.io.File;
import java.io.FileOutputStream;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Date;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Eingebauter Player (libmpv). Eigener Task, damit FerroDL neben dem Mini-Player (Bild-im-Bild)
 * benutzbar bleibt. Die Position wird laufend gemeldet (Player.report) und geht deshalb auch dann
 * nicht verloren, wenn Android die App beendet.
 */
public class PlayerActivity extends Activity implements SurfaceHolder.Callback, MPVLib.EventObserver {
    static final String KEY = "key";
    static final String TITLE = "title";
    static final String POSITION = "position";

    private static final String ACTION = "dev.ferrodl.app.PLAYER";
    private static final String WHAT = "what";
    private static final int TOGGLE = 1, BACK = 2, FORWARD = 3;
    private static final int STEP = 10;
    private static final long SAVE_EVERY = 5000, HIDE_AFTER = 3500;
    private static final float[] SPEEDS = {0.5f, 0.75f, 1f, 1.25f, 1.5f, 1.75f, 2f, 2.5f, 3f};
    /** Tempo, solange der Finger auf dem Bild liegt */
    private static final float HOLD_SPEED = 2f;
    /** Laufende Wiedergabe; nach einem Prozessende ist eine Stream-Adresse nicht mehr gueltig */
    private static String live;

    private final Handler ui = new Handler(Looper.getMainLooper());
    private MPVLib mpv;
    private SharedPreferences prefs;

    /** Dateipfad oder Stream-Adresse */
    private String key;
    private String title;
    private int startAt;
    /** Millisekunden; pos < 0: noch nichts abgespielt */
    private long pos = -1, duration;
    /** angezeigte Stelle (beim Ziehen und Wischen nicht `pos`) */
    private long shown;
    private boolean loadPending, reported, failed, paused, started, holding, dragging, pausedByFocus;
    private double aspect;
    private float speed = 1f;

    private FrameLayout controls;
    private LinearLayout middle, bottom;
    private TextView titleView, time, total, rest, speedButton, message, cache, busyText;
    private int[] cacheLimits = {64, 0};
    private ImageButton play;
    private SeekBar bar;
    private LinearLayout speeds;
    private ProgressBar busy;

    private AudioManager audio;
    private AudioFocusRequest focus;
    private MediaSession session;

    private final BroadcastReceiver receiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context c, Intent i) {
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(i.getAction())) {
                setPaused(true); // Kopfhoerer abgezogen
                return;
            }
            switch (i.getIntExtra(WHAT, 0)) {
                case TOGGLE: setPaused(!paused); break;
                case BACK: jump(-STEP); break;
                case FORWARD: jump(STEP); break;
            }
        }
    };
    private final Runnable hide = () -> showControls(false);
    private final Runnable save = new Runnable() {
        @Override
        public void run() {
            if (!paused) report(false);
            else showPosition(shown); // das Ende rueckt in der Pause nach hinten
            ui.postDelayed(this, SAVE_EVERY);
        }
    };

    // ------------------------------------------------------------ Lebenslauf

    @Override
    protected void onCreate(Bundle state) {
        requestWindowFeature(Window.FEATURE_NO_TITLE);
        super.onCreate(state);
        take(getIntent());
        if (state != null) startAt = state.getInt(POSITION, startAt);
        if (key == null || state != null && key.startsWith("http") && !key.equals(live)) {
            finishAndRemoveTask();
            return;
        }
        prefs = getSharedPreferences("player", MODE_PRIVATE);
        speed = prefs.getFloat("speed", 1f);
        if (Build.VERSION.SDK_INT >= 28) {
            getWindow().getAttributes().layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
        }
        SurfaceView surface = build();
        try {
            mpv = createMpv();
        } catch (Throwable e) { // auch UnsatisfiedLinkError
            fail("Der Player lässt sich nicht starten: " + e);
            return;
        }
        HandlerThread t = new HandlerThread("mpv");
        t.start();
        commands = new Handler(t.getLooper());
        surface.getHolder().addCallback(this);

        audio = (AudioManager) getSystemService(AUDIO_SERVICE);
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build())
                .setWillPauseWhenDucked(true)
                .setOnAudioFocusChangeListener(this::focusChanged, ui)
                .build();
        session = new MediaSession(this, "FerroDL");
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { setPaused(false); }
            @Override public void onPause() { setPaused(true); }
            @Override public void onSeekTo(long ms) { seekTo(ms); }
            @Override public void onFastForward() { jump(STEP); }
            @Override public void onRewind() { jump(-STEP); }
        }, ui);
        IntentFilter f = new IntentFilter(ACTION);
        f.addAction(AudioManager.ACTION_AUDIO_BECOMING_NOISY);
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(receiver, f, Context.RECEIVER_NOT_EXPORTED);
        else registerReceiver(receiver, f);
        ui.postDelayed(save, SAVE_EVERY);
        begin();
    }

    private void take(Intent i) {
        key = i.getStringExtra(KEY);
        title = i.getStringExtra(TITLE);
        startAt = i.getIntExtra(POSITION, 0);
    }

    /** Anderes Video, waehrend der Player (oft als Mini-Player) schon laeuft */
    @Override
    protected void onNewIntent(Intent i) {
        super.onNewIntent(i);
        // ohne Video (Benachrichtigung "Video pausiert"): nur nach vorn holen
        if (mpv == null || !i.hasExtra(KEY)) return;
        report(true);
        setIntent(i);
        take(i);
        begin();
        if (surfaceReady) load();
    }

    /** Anzeige auf das neue Video stellen; geladen wird, sobald es eine Bildflaeche gibt */
    private void begin() {
        live = key;
        pos = -1;
        duration = 0;
        reported = false;
        loadPending = true;
        titleView.setText(title);
        setFailed(false);
        note(null);
        showCache(null);
        setBusy(true);
        bar.setMax(Math.max(1, startAt));
        bar.setSecondaryProgress(0);
        total.setText("");
        showPosition(startAt);
        setPaused(false);
        showControls(true);
    }

    @Override
    protected void onStart() {
        super.onStart();
        started = true;
    }

    @Override
    protected void onResume() {
        super.onResume();
        DownloadService.playerHidden(this, false);
    }

    @Override
    protected void onPause() {
        // schon hier: in onStop erlaubt Android den Start des Dienstes nicht mehr
        if (mpv != null && !isFinishing() && !isInPictureInPictureMode()) DownloadService.playerHidden(this, true);
        super.onPause();
    }

    @Override
    protected void onStop() {
        started = false;
        // Mini-Player zu, Bildschirm aus oder andere App ohne Mini-Player
        if (mpv != null) {
            setPaused(true);
            report(false);
        }
        super.onStop();
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        out.putInt(POSITION, (int) (pos >= 0 ? pos : startAt));
    }

    @Override
    protected void onDestroy() {
        ui.removeCallbacksAndMessages(null);
        if (mpv != null) {
            report(true);
            tell(m -> {
                m.removeObserver(this);
                m.destroy();
            });
            mpv = null;
            commands.getLooper().quitSafely();
            unregisterReceiver(receiver);
            audio.abandonAudioFocusRequest(focus);
            session.release();
        }
        super.onDestroy();
    }

    @Override
    public void onBackPressed() {
        finishAndRemoveTask();
    }

    @Override
    public void onWindowFocusChanged(boolean has) {
        super.onWindowFocusChanged(has);
        if (has) fullscreen();
    }

    @SuppressWarnings("deprecation")
    private void fullscreen() {
        getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                | View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                | View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
    }

    /** Position melden: laufend (`last` = false) und einmal zum Schluss */
    private void report(boolean last) {
        if (reported || key == null) return;
        reported = last;
        if (pos >= 0) Player.report(this, key, pos, duration, last);
        else if (last) Player.report(this, key, startAt, -1, true); // nie angefangen
    }

    private void ended() {
        if (!reported) {
            reported = true;
            Player.report(this, key, -1, duration, true);
        }
        finishAndRemoveTask();
    }

    // ------------------------------------------------------------ mpv

    private MPVLib createMpv() {
        MPVLib m = MPVLib.create(getApplicationContext());
        if (m == null) throw new IllegalStateException("libmpv");
        String[][] options = {
            {"config", "no"}, {"load-scripts", "no"}, {"ytdl", "no"}, {"osd-level", "0"},
            {"input-default-bindings", "no"}, {"save-position-on-quit", "no"}, {"sub-auto", "no"},
            {"profile", "fast"}, {"vo", "gpu"}, {"gpu-context", "android"}, {"opengl-es", "yes"},
            {"hwdec", "mediacodec,mediacodec-copy"}, {"hwdec-codecs", "h264,hevc,mpeg4,mpeg2video,vp8,vp9,av1"},
            {"ao", "audiotrack,opensles"}, {"force-window", "no"}, {"idle", "yes"}, {"keep-open", "no"},
            {"demuxer-max-back-bytes", "32MiB"},
        };
        for (String[] o : options) m.setOptionString(o[0], o[1]);
        String ca = certificates();
        if (ca != null) {
            m.setOptionString("tls-ca-file", ca);
            m.setOptionString("tls-verify", "yes");
        }
        m.init();
        m.addObserver(this);
        m.observeProperty("time-pos", MPVLib.MpvFormat.MPV_FORMAT_DOUBLE);
        m.observeProperty("duration", MPVLib.MpvFormat.MPV_FORMAT_DOUBLE);
        m.observeProperty("demuxer-cache-time", MPVLib.MpvFormat.MPV_FORMAT_DOUBLE);
        m.observeProperty("demuxer-cache-state", MPVLib.MpvFormat.MPV_FORMAT_STRING);
        m.observeProperty("video-params/aspect", MPVLib.MpvFormat.MPV_FORMAT_DOUBLE);
        m.observeProperty("paused-for-cache", MPVLib.MpvFormat.MPV_FORMAT_FLAG);
        return m;
    }

    /** Zertifikate des Systems als Datei: libmpv kennt Androids Speicher nicht */
    private String certificates() {
        File f = new File(getCacheDir(), "ca.pem");
        if (f.length() > 0 && System.currentTimeMillis() - f.lastModified() < 7 * 86400000L) return f.getPath();
        File tmp = new File(getCacheDir(), "ca.tmp");
        try (FileOutputStream o = new FileOutputStream(tmp)) {
            KeyStore ks = KeyStore.getInstance("AndroidCAStore");
            ks.load(null);
            for (String a : Collections.list(ks.aliases())) {
                if (!a.startsWith("system:")) continue;
                o.write(("-----BEGIN CERTIFICATE-----\n" + Base64.encodeToString(ks.getCertificate(a).getEncoded(), Base64.DEFAULT)
                        + "-----END CERTIFICATE-----\n").getBytes("US-ASCII"));
            }
        } catch (Exception e) {
            android.util.Log.w("FerroDL", "Zertifikate: " + e);
            return null;
        }
        return tmp.renameTo(f) ? f.getPath() : null;
    }

    /** Befehl an mpv. Eigener Thread: mpv antwortet erst, wenn z. B. das Bild aufgebaut ist, so lange stuende die Bedienung. */
    private void tell(Consumer<MPVLib> what) {
        MPVLib m = mpv;
        if (m != null) commands.post(() -> what.accept(m));
    }

    private void tell(String property, String value) {
        tell(m -> m.setPropertyString(property, value));
    }

    private void tell(String property, double value) {
        tell(m -> m.setPropertyDouble(property, value));
    }

    private void command(String[] c) {
        tell(m -> m.command(c));
    }

    private void load() {
        loadPending = false;
        cacheLimits = Player.cacheLimits(this);
        tell("demuxer-max-bytes", cacheLimits[0] + "MiB");
        // ohne Grenze: Vorgabe von mpv (1000 Stunden)
        tell("cache-secs", String.valueOf(cacheLimits[1] > 0 ? cacheLimits[1] : 3600000));
        tell("start", String.format(Locale.ROOT, "%.3f", startAt / 1000.0));
        tell("force-media-title", title == null ? "" : title);
        tell("speed", speed);
        command(new String[] {"loadfile", key});
        audio.requestAudioFocus(focus);
    }

    private boolean surfaceReady, videoOff;
    private Handler commands;

    @Override
    public void surfaceCreated(SurfaceHolder h) {
        if (mpv == null) return;
        surfaceReady = true;
        tell(m -> {
            m.attachSurface(h.getSurface());
            m.setOptionString("force-window", "yes");
        });
        if (videoOff) tell("vo", "gpu");
        videoOff = false;
        if (loadPending) load();
    }

    @Override
    public void surfaceChanged(SurfaceHolder h, int format, int width, int height) {
        if (mpv != null) tell("android-surface-size", width + "x" + height);
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder h) {
        surfaceReady = false;
        if (mpv == null) return;
        videoOff = true;
        CountDownLatch done = new CountDownLatch(1);
        tell(m -> {
            m.setPropertyString("vo", "null");
            m.setPropertyString("force-window", "no");
            m.detachSurface();
            done.countDown();
        });
        try { // danach gibt Android die Flaeche frei
            done.await(2, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    // Rueckrufe kommen aus einem eigenen Thread
    @Override
    public void eventProperty(String name, double value) {
        ui.post(() -> {
            // nach dem Wechsel auf ein anderes Video kommt noch Altes an
            if (mpv == null || loadPending || reported) return;
            switch (name) {
                case "time-pos":
                    if (pos < 0) return; // zaehlt erst ab PLAYBACK_RESTART
                    pos = Math.max(0, (long) (value * 1000));
                    if (!dragging) showPosition(pos);
                    break;
                case "duration":
                    duration = (long) (value * 1000);
                    bar.setMax((int) Math.max(1, duration));
                    total.setText(clock(duration));
                    showPosition(shown);
                    break;
                case "demuxer-cache-time": // bis hierhin vorgeladen
                    bar.setSecondaryProgress((int) (value * 1000));
                    break;
                case "video-params/aspect":
                    aspect = value;
                    updateMini();
                    break;
            }
        });
    }

    @Override
    public void eventProperty(String name, boolean value) {
        ui.post(() -> {
            if (name.equals("paused-for-cache")) setBusy(value);
        });
    }

    @Override
    public void eventProperty(String name, String value) {
        if (!name.equals("demuxer-cache-state")) return;
        ui.post(() -> {
            // Dateien vom Geraet: nichts, worauf man wartet
            if (mpv == null || loadPending || reported || !key.startsWith("http")) return;
            try {
                showCache(new JSONObject(value));
            } catch (JSONException e) {
                showCache(null); // gerade nichts geladen
            }
        });
    }

    /** Vorsprung, Menge, Fuellstand (die naehere der beiden Grenzen) und Ladetempo */
    private void showCache(JSONObject s) {
        if (s == null) {
            cache.setText("");
            busyText.setText("");
            return;
        }
        // nicht "cache-duration": weicht manchmal von der Zeitleiste ab
        double secs = Math.max(0, s.optDouble("cache-end", 0) - Math.max(pos, 0) / 1000.0);
        double mb = s.optDouble("fw-bytes", 0) / (1 << 20), rate = s.optDouble("raw-input-rate", 0);
        double full = 100 * Math.max(mb / cacheLimits[0], cacheLimits[1] > 0 ? secs / cacheLimits[1] : 0);
        String speed = rate >= 1e6 ? String.format(Locale.GERMANY, "%.1f MB/s", rate / 1e6) : Math.round(rate / 1e3) + " KB/s";
        boolean end = s.optBoolean("eof");
        // voll: es laedt nur noch nach, was gerade verbraucht wurde; das Tempo sagt dann nichts
        String state = end ? "bis zum Ende" : full >= 98 ? "voll" : Math.round(full) + " % voll · " + speed;
        cache.setText("Vorgeladen " + clock((long) (secs * 1000)) + " · " + Math.round(mb) + " MB · " + state);
        busyText.setText(end ? "" : speed);
    }

    private void setBusy(boolean on) {
        busy.setVisibility(on ? View.VISIBLE : View.GONE);
        busyText.setVisibility(busy.getVisibility());
    }

    @Override
    public void event(int id) {
        if (id != MPVLib.MpvEvent.MPV_EVENT_PLAYBACK_RESTART) return;
        ui.post(() -> {
            if (mpv == null || loadPending) return;
            setBusy(false);
            String of = key;
            tell(m -> {
                Double t = m.getPropertyDouble("time-pos");
                ui.post(() -> {
                    if (mpv == null || loadPending || reported || !of.equals(key)) return;
                    if (t != null) pos = Math.max(0, (long) (t * 1000));
                    updateState();
                });
            });
        });
    }

    @Override
    public void eventEndFile(int reason, int error) {
        ui.post(() -> {
            if (mpv == null || loadPending) return;
            if (reason == MPVLib.MpvEndFileReason.MPV_END_FILE_REASON_ERROR) {
                fail("Das Video lässt sich nicht abspielen (Fehler " + error + ").");
            } else if (reason == MPVLib.MpvEndFileReason.MPV_END_FILE_REASON_EOF) {
                // reisst die Verbindung ab, meldet mpv ebenfalls das Ende
                if (duration > 0 && pos < duration - Math.max(15000, duration / 20)) fail("Die Verbindung ist abgebrochen. Deine Stelle ist gespeichert.");
                else ended();
            }
        });
    }

    private void fail(String text) {
        report(true);
        setBusy(false);
        setFailed(true);
        note(text);
        showControls(true);
    }

    /** Fehlerseite: nur Titel, Meldung und Schliessen */
    private void setFailed(boolean on) {
        failed = on;
        middle.setVisibility(on ? View.GONE : View.VISIBLE);
        bottom.setVisibility(on ? View.GONE : View.VISIBLE);
    }

    /** Einblendung ueber dem Bild; null: weg */
    private void note(String text) {
        message.setText(text);
        message.setVisibility(text == null ? View.GONE : View.VISIBLE);
    }

    // ------------------------------------------------------------ Steuerung

    private void setPaused(boolean on) {
        if (mpv == null) return;
        paused = on;
        pausedByFocus = false;
        tell(m -> m.setPropertyBoolean("pause", on));
        if (!on && !loadPending) audio.requestAudioFocus(focus);
        play.setImageResource(on ? R.drawable.player_play : R.drawable.player_pause);
        play.setContentDescription(on ? "Abspielen" : "Pause");
        play.setKeepScreenOn(!on);
        if (on) report(false);
        updateState();
        updateMini();
        if (controls.getVisibility() == View.VISIBLE) showControls(true);
    }

    private void focusChanged(int change) {
        if (change == AudioManager.AUDIOFOCUS_GAIN) {
            if (pausedByFocus && started) setPaused(false);
        } else if (!paused) {
            setPaused(true);
            // nach einem Anruf weiterspielen, nach einer anderen Musik-App nicht
            pausedByFocus = change != AudioManager.AUDIOFOCUS_LOSS;
        }
    }

    private void seekTo(long ms) {
        if (mpv == null || pos < 0) return;
        pos = Math.max(0, duration > 0 ? Math.min(ms, duration - 500) : ms);
        command(new String[] {"seek", String.format(Locale.ROOT, "%.3f", pos / 1000.0), "absolute"});
        showPosition(pos);
        report(false);
        updateState();
    }

    private void jump(int seconds) {
        seekTo(pos + seconds * 1000L);
    }

    private void setSpeed(float s) {
        speed = s;
        prefs.edit().putFloat("speed", s).apply();
        tell("speed", s);
        showSpeed();
        updateState();
    }

    private void hold(boolean on) {
        if (holding == on || mpv == null) return;
        holding = on;
        tell("speed", on ? Math.max(HOLD_SPEED, speed) : speed);
        note(on ? speedText(Math.max(HOLD_SPEED, speed)) + ", solange du hältst" : null);
    }

    // Wischen wie in der App mpv: waagerecht spulen, links Helligkeit, rechts Lautstaerke
    private static final int NONE = 0, SEEK = 1, BRIGHTNESS = 2, VOLUME = 3, IGNORE = 4;
    /** Einmal quer ueber den Bildschirm */
    private static final long SWIPE_SEEK = 150_000;
    private int swipe;
    private float swipeFrom;
    private long swipeTo;

    private void swipe(MotionEvent from, MotionEvent to, View area) {
        float dx = to.getX() - from.getX(), dy = from.getY() - to.getY();
        int w = area.getWidth(), h = area.getHeight();
        if (swipe == NONE) {
            // am Rand beginnen die Gesten des Systems
            int edge = dp(28);
            if (from.getX() < edge || from.getX() > w - edge || from.getY() < edge || from.getY() > h - edge) {
                swipe = IGNORE;
            } else if (Math.abs(dx) > Math.abs(dy)) {
                swipe = pos < 0 ? IGNORE : SEEK;
                swipeFrom = pos;
            } else if (from.getX() < w / 2f) {
                swipe = BRIGHTNESS;
                swipeFrom = brightness();
            } else {
                swipe = VOLUME;
                swipeFrom = audio.getStreamVolume(AudioManager.STREAM_MUSIC) / (float) audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
            }
        }
        float level = Math.max(0, Math.min(1, swipeFrom + dy / (h * 0.6f)));
        switch (swipe) {
            case SEEK:
                dragging = true;
                swipeTo = Math.max(0, Math.min(duration > 0 ? duration : Long.MAX_VALUE, (long) (swipeFrom + dx / w * SWIPE_SEEK)));
                long by = swipeTo - (long) swipeFrom;
                showPosition(swipeTo);
                note(clock(swipeTo) + "  (" + (by < 0 ? "−" : "+") + clock(Math.abs(by)) + ")");
                break;
            case BRIGHTNESS:
                WindowManager.LayoutParams p = getWindow().getAttributes();
                p.screenBrightness = Math.max(0.01f, level);
                getWindow().setAttributes(p);
                note("Helligkeit " + Math.round(level * 100) + " %");
                break;
            case VOLUME:
                int max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
                try {
                    audio.setStreamVolume(AudioManager.STREAM_MUSIC, Math.round(level * max), 0);
                } catch (SecurityException e) { // "Bitte nicht stoeren"
                    android.util.Log.w("FerroDL", "Lautstaerke: " + e);
                }
                note("Lautstärke " + audio.getStreamVolume(AudioManager.STREAM_MUSIC) * 100 / max + " %");
                break;
        }
    }

    private float brightness() {
        float own = getWindow().getAttributes().screenBrightness;
        return own >= 0 ? own : Settings.System.getInt(getContentResolver(), Settings.System.SCREEN_BRIGHTNESS, 128) / 255f;
    }

    private void swipeDone(boolean apply) {
        int was = swipe;
        swipe = NONE;
        if (was == NONE || was == IGNORE) return;
        note(null);
        if (was == SEEK) {
            dragging = false;
            if (apply) seekTo(swipeTo);
        }
    }

    private void updateState() {
        if (session == null) return;
        session.setPlaybackState(new PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                        | PlaybackState.ACTION_SEEK_TO | PlaybackState.ACTION_FAST_FORWARD | PlaybackState.ACTION_REWIND)
                .setState(paused ? PlaybackState.STATE_PAUSED : PlaybackState.STATE_PLAYING, Math.max(0, pos), speed)
                .build());
        session.setActive(true);
    }

    // ------------------------------------------------------------ Mini-Player (Bild-im-Bild)

    private boolean canMini() {
        return getPackageManager().hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE);
    }

    private RemoteAction action(int what, int icon, String text) {
        Intent i = new Intent(ACTION).setPackage(getPackageName()).putExtra(WHAT, what);
        return new RemoteAction(Icon.createWithResource(this, icon), text, text,
                PendingIntent.getBroadcast(this, what, i, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE));
    }

    private PictureInPictureParams miniParams() {
        List<RemoteAction> a = new ArrayList<>();
        a.add(action(BACK, R.drawable.player_back, "10 Sekunden zurück"));
        a.add(paused ? action(TOGGLE, R.drawable.player_play, "Abspielen") : action(TOGGLE, R.drawable.player_pause, "Pause"));
        a.add(action(FORWARD, R.drawable.player_forward, "10 Sekunden vor"));
        // Android erlaubt hoechstens 2,39:1
        double r = aspect > 0 ? Math.max(0.42, Math.min(2.38, aspect)) : 16 / 9.0;
        PictureInPictureParams.Builder b = new PictureInPictureParams.Builder()
                .setActions(a).setAspectRatio(new Rational((int) (r * 1000), 1000));
        // ab Android 12 von selbst, auch bei der Wischgeste
        if (Build.VERSION.SDK_INT >= 31) b.setAutoEnterEnabled(!paused);
        return b.build();
    }

    private void updateMini() {
        if (!canMini()) return;
        try {
            setPictureInPictureParams(miniParams());
        } catch (RuntimeException e) {
            android.util.Log.w("FerroDL", "Mini-Player: " + e);
        }
    }

    private void enterMini() {
        try {
            if (canMini() && enterPictureInPictureMode(miniParams())) return;
        } catch (RuntimeException e) {
            android.util.Log.w("FerroDL", "Mini-Player: " + e);
        }
        android.widget.Toast.makeText(this, "Der Mini-Player ist für FerroDL in den Android-Einstellungen ausgeschaltet",
                android.widget.Toast.LENGTH_LONG).show();
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        if (Build.VERSION.SDK_INT < 31 && mpv != null && !paused && canMini()) enterMini();
    }

    @Override
    public void onPictureInPictureModeChanged(boolean mini, Configuration c) {
        super.onPictureInPictureModeChanged(mini, c);
        showControls(!mini);
        if (mini) DownloadService.playerHidden(this, false);
        // weggewischt statt vergroessert
        if (!mini && !started) finishAndRemoveTask();
    }

    // ------------------------------------------------------------ Oberflaeche

    private int dp(float v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private static String clock(long ms) {
        long s = Math.max(0, ms) / 1000;
        return s >= 3600 ? String.format(Locale.ROOT, "%d:%02d:%02d", s / 3600, s / 60 % 60, s % 60)
                : String.format(Locale.ROOT, "%d:%02d", s / 60, s % 60);
    }

    /** 1.5 -> "1,5×" */
    private static String speedText(float s) {
        String t = String.valueOf(s).replace('.', ',');
        return (t.endsWith(",0") ? t.substring(0, t.length() - 2) : t) + "×";
    }

    private void showPosition(long ms) {
        shown = ms;
        if (controls.getVisibility() != View.VISIBLE) return;
        time.setText(clock(ms));
        bar.setProgress((int) ms);
        showRest(ms);
    }

    /** Restzeit und Uhrzeit des Endes beim eingestellten Tempo */
    private void showRest(long ms) {
        if (duration <= 0) {
            rest.setText("");
            return;
        }
        long left = (long) (Math.max(0, duration - ms) / speed);
        rest.setText("noch " + clock(left) + " · Ende "
                + DateFormat.getTimeFormat(this).format(new Date(System.currentTimeMillis() + left)));
    }

    private void showControls(boolean on) {
        ui.removeCallbacks(hide);
        boolean mini = isInPictureInPictureMode();
        controls.setVisibility(on && !mini ? View.VISIBLE : View.GONE);
        if (!on || mini) speeds.setVisibility(View.GONE);
        if (!dragging) showPosition(shown);
        if (on && !paused && !dragging && !failed) ui.postDelayed(hide, HIDE_AFTER);
    }

    private TextView text(float size) {
        TextView t = new TextView(this);
        t.setTextColor(Color.WHITE);
        t.setTextSize(size);
        return t;
    }

    private ImageButton button(int icon, String what, int size, Runnable r) {
        ImageButton b = new ImageButton(this);
        b.setImageResource(icon);
        b.setContentDescription(what);
        b.setScaleType(ImageButton.ScaleType.FIT_CENTER);
        b.setPadding(dp(size / 4f), dp(size / 4f), dp(size / 4f), dp(size / 4f));
        GradientDrawable bg = new GradientDrawable();
        bg.setShape(GradientDrawable.OVAL);
        bg.setColor(0x66000000);
        b.setBackground(bg);
        b.setOnClickListener(v -> {
            r.run();
            showControls(true);
        });
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(dp(size), dp(size));
        p.setMargins(dp(8), dp(4), dp(8), dp(4));
        b.setLayoutParams(p);
        return b;
    }

    /** Runde Schaltflaeche mit Text */
    private TextView chip(String label, boolean active) {
        TextView t = text(16);
        t.setText(label);
        t.setGravity(Gravity.CENTER);
        t.setMinWidth(dp(56));
        t.setPadding(dp(14), dp(10), dp(14), dp(10));
        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dp(22));
        bg.setColor(active ? Color.WHITE : 0x99333333);
        t.setTextColor(active ? Color.BLACK : Color.WHITE);
        t.setBackground(bg);
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        p.setMargins(dp(4), 0, dp(4), 0);
        t.setLayoutParams(p);
        return t;
    }

    /** Duenne Linie: ganz, vorgeladen, abgespielt */
    private LayerDrawable barTrack() {
        LayerDrawable d = new LayerDrawable(new Drawable[] {
            new ColorDrawable(0x40FFFFFF),
            new ClipDrawable(new ColorDrawable(0x99FFFFFF), Gravity.START, ClipDrawable.HORIZONTAL),
            new ClipDrawable(new ColorDrawable(Color.WHITE), Gravity.START, ClipDrawable.HORIZONTAL),
        });
        int[] ids = {android.R.id.background, android.R.id.secondaryProgress, android.R.id.progress};
        for (int i = 0; i < ids.length; i++) {
            d.setId(i, ids[i]);
            d.setLayerHeight(i, dp(3));
            d.setLayerGravity(i, Gravity.CENTER_VERTICAL);
        }
        return d;
    }

    private void showSpeed() {
        speedButton.setText("Tempo " + speedText(speed));
        showRest(shown);
        speeds.removeAllViews();
        for (float s : SPEEDS) {
            TextView c = chip(speedText(s), s == speed);
            c.setOnClickListener(v -> {
                setSpeed(s);
                showControls(true);
            });
            // alle Stufen nebeneinander, auch auf schmalen Bildschirmen ohne Wischen
            c.setTextSize(13);
            c.setMinWidth(0);
            c.setPadding(0, dp(12), 0, dp(12));
            LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1);
            p.setMargins(dp(2), 0, dp(2), 0);
            speeds.addView(c, p);
        }
    }

    private LinearLayout row() {
        LinearLayout l = new LinearLayout(this);
        l.setGravity(Gravity.CENTER_VERTICAL);
        return l;
    }

    private SurfaceView build() {
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        SurfaceView surface = new SurfaceView(this);
        root.addView(surface);
        GestureDetector g = new GestureDetector(this, new GestureDetector.SimpleOnGestureListener() {
            @Override public boolean onDown(MotionEvent e) { return true; }
            @Override public boolean onSingleTapConfirmed(MotionEvent e) {
                showControls(controls.getVisibility() != View.VISIBLE);
                return true;
            }
            @Override public boolean onDoubleTap(MotionEvent e) {
                float x = e.getX() / Math.max(1, root.getWidth());
                if (x < 0.35f) jump(-STEP);
                else if (x > 0.65f) jump(STEP);
                else setPaused(!paused);
                return true;
            }
            @Override public void onLongPress(MotionEvent e) {
                if (!paused && !failed && pos >= 0) hold(true);
            }
            @Override public boolean onScroll(MotionEvent from, MotionEvent to, float x, float y) {
                if (from != null && !failed && mpv != null && !holding) swipe(from, to, root);
                return true;
            }
        });
        root.setOnTouchListener((v, e) -> {
            boolean used = g.onTouchEvent(e);
            int a = e.getActionMasked();
            if (a == MotionEvent.ACTION_UP || a == MotionEvent.ACTION_CANCEL) {
                hold(false);
                swipeDone(a == MotionEvent.ACTION_UP);
            }
            return used;
        });

        busy = new ProgressBar(this);
        root.addView(busy, new FrameLayout.LayoutParams(dp(96), dp(96), Gravity.CENTER));
        busyText = text(14);
        busyText.setShadowLayer(4, 0, 0, Color.BLACK);
        FrameLayout.LayoutParams bp = new FrameLayout.LayoutParams(-2, -2, Gravity.CENTER);
        bp.topMargin = dp(66);
        root.addView(busyText, bp);

        controls = new FrameLayout(this);
        LinearLayout top = row();
        top.addView(button(R.drawable.player_close, "Schließen", 48, this::finishAndRemoveTask));
        titleView = text(16);
        titleView.setMaxLines(2);
        titleView.setEllipsize(android.text.TextUtils.TruncateAt.END);
        titleView.setShadowLayer(4, 0, 0, Color.BLACK);
        top.addView(titleView, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        if (canMini()) top.addView(button(R.drawable.player_mini, "Mini-Player", 48, this::enterMini));
        controls.addView(top, new FrameLayout.LayoutParams(-1, -2, Gravity.TOP));

        middle = row();
        play = button(R.drawable.player_pause, "Pause", 72, () -> setPaused(!paused));
        middle.addView(button(R.drawable.player_back, "10 Sekunden zurück", 56, () -> jump(-STEP)));
        middle.addView(play);
        middle.addView(button(R.drawable.player_forward, "10 Sekunden vor", 56, () -> jump(STEP)));
        controls.addView(middle, new FrameLayout.LayoutParams(-2, -2, Gravity.CENTER));

        bottom = new LinearLayout(this);
        bottom.setOrientation(LinearLayout.VERTICAL);
        bottom.setPadding(dp(8), dp(8), dp(8), dp(8));
        bottom.setBackground(new GradientDrawable(GradientDrawable.Orientation.BOTTOM_TOP, new int[] {0xCC000000, 0}));
        speeds = row();
        speeds.setVisibility(View.GONE);
        bottom.addView(speeds, new LinearLayout.LayoutParams(-1, -2));
        LinearLayout line = row();
        time = text(14);
        total = text(14);
        bar = new SeekBar(this);
        bar.setProgressDrawable(barTrack());
        bar.setThumbTintList(ColorStateList.valueOf(Color.WHITE));
        bar.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override public void onProgressChanged(SeekBar s, int p, boolean user) {
                if (user) showPosition(p);
            }
            @Override public void onStartTrackingTouch(SeekBar s) {
                dragging = true;
                showControls(true);
            }
            @Override public void onStopTrackingTouch(SeekBar s) {
                dragging = false;
                seekTo(s.getProgress());
                showControls(true);
            }
        });
        line.addView(time);
        line.addView(bar, new LinearLayout.LayoutParams(0, dp(44), 1));
        line.addView(total);
        bottom.addView(line);
        cache = text(12);
        cache.setTextColor(0xCCFFFFFF);
        cache.setGravity(Gravity.CENTER);
        bottom.addView(cache, new LinearLayout.LayoutParams(-1, -2));
        LinearLayout tools = row();
        speedButton = chip("", false);
        speedButton.setOnClickListener(v -> {
            speeds.setVisibility(speeds.getVisibility() == View.VISIBLE ? View.GONE : View.VISIBLE);
            showControls(true);
        });
        tools.addView(speedButton);
        rest = text(14);
        rest.setGravity(Gravity.CENTER);
        tools.addView(rest, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        tools.addView(button(R.drawable.player_rotate, "Drehen", 44, () -> setRequestedOrientation(
                getResources().getConfiguration().orientation == Configuration.ORIENTATION_LANDSCAPE
                        ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT : ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE)));
        bottom.addView(tools);
        controls.addView(bottom, new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM));
        controls.setOnApplyWindowInsetsListener((v, in) -> {
            int l = in.getStableInsetLeft(), t = in.getStableInsetTop(), r = in.getStableInsetRight(), b = in.getStableInsetBottom();
            if (Build.VERSION.SDK_INT >= 28 && in.getDisplayCutout() != null) {
                l = Math.max(l, in.getDisplayCutout().getSafeInsetLeft());
                t = Math.max(t, in.getDisplayCutout().getSafeInsetTop());
                r = Math.max(r, in.getDisplayCutout().getSafeInsetRight());
                b = Math.max(b, in.getDisplayCutout().getSafeInsetBottom());
            }
            v.setPadding(l, t, r, b);
            return in;
        });
        root.addView(controls);

        message = text(16);
        message.setGravity(Gravity.CENTER);
        message.setPadding(dp(16), dp(10), dp(16), dp(10));
        message.setBackgroundColor(0xB0000000);
        message.setVisibility(View.GONE);
        FrameLayout.LayoutParams mp = new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        mp.topMargin = dp(120);
        root.addView(message, mp);
        showSpeed();
        setContentView(root);
        return surface;
    }
}
