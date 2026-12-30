package dev.ferrodl.app;

import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.net.Uri;
import android.os.Environment;
import android.provider.DocumentsContract;
import android.widget.Toast;
import java.io.File;
import android.os.Build;
import android.os.Bundle;

/**
 * Duenne Huelle um NativeActivity (die App selbst ist Rust):
 * nimmt per "Teilen" gesendete Links an und oeffnet das Teilen-Menue.
 */
public class MainActivity extends NativeActivity {
    private static String pending;
    /** Geteilt ueber den Eintrag "Mit FerroDL abspielen". */
    private static String pendingPlay;
    /** Application-Context: bleibt gueltig, wenn die Activity geschlossen wird. */
    private static volatile Context appContext;
    /** Sichtbare Activity (fuer das Teilen-Menue), null wenn keine existiert. */
    private static volatile MainActivity current;
    /** Liste ist gerade zu sehen: dann keine Fertig-Benachrichtigung. */
    private static volatile boolean visible;
    /** Neuer Link aus der Zwischenablage, noch nicht abgeholt. */
    private static String clip;
    /** Zeitstempel des zuletzt gelesenen Clips: jeden Clip nur einmal lesen. */
    private static long lastClipTime = -1;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        appContext = getApplicationContext();
        current = this;
        // Android 13+: ohne Erlaubnis ist die Download-Benachrichtigung unsichtbar
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission("android.permission.POST_NOTIFICATIONS") != 0) {
            requestPermissions(new String[] {"android.permission.POST_NOTIFICATIONS"}, 1);
        }
        if (savedInstanceState == null) {
            grab(getIntent());
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        current = this;
        visible = true;
    }

    @Override
    protected void onPause() {
        visible = false;
        super.onPause();
    }

    /**
     * Android liest die Zwischenablage nur fuer die App im Vordergrund mit Fokus.
     * Gelesen wird nur ein neuer Clip mit Text: die Beschreibung (Typ, Zeitstempel)
     * loest noch keinen "eingefuegt"-Hinweis von Android 12+ aus.
     */
    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (!hasFocus || Build.VERSION.SDK_INT < 26) return;
        try {
            ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            if (cm == null || !cm.hasPrimaryClip()) return;
            ClipDescription d = cm.getPrimaryClipDescription();
            if (d == null) return;
            long t = d.getTimestamp();
            if (t == lastClipTime) return;
            boolean first = lastClipTime == -1;
            lastClipTime = t;
            // Was schon beim App-Start in der Zwischenablage lag, nur wenn es frisch ist (< 2 min)
            if (first && System.currentTimeMillis() - t > 120000) return;
            if (!d.hasMimeType("text/*")) return;
            ClipData data = cm.getPrimaryClip();
            if (data == null || data.getItemCount() == 0) return;
            CharSequence text = data.getItemAt(0).coerceToText(this);
            if (text == null) return;
            String s = text.toString();
            if (!s.contains("http://") && !s.contains("https://") && !s.contains("ftp://")) return;
            synchronized (MainActivity.class) {
                clip = s;
            }
        } catch (Exception e) {
            // Zwischenablage nicht lesbar: dann eben kein Hinweis
        }
    }

    /** Wird aus Rust abgefragt; liefert einen neuen Link aus der Zwischenablage genau einmal. */
    public static synchronized String takeNewClip() {
        String s = clip;
        clip = null;
        return s;
    }

    @Override
    protected void onDestroy() {
        if (current == this) current = null;
        super.onDestroy();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        grab(intent);
    }

    private static synchronized void put(String s) {
        pending = pending == null ? s : pending + " " + s;
    }

    private static void grab(Intent i) {
        if (i == null) return;
        String action = i.getAction();
        if (Intent.ACTION_SEND.equals(action) || Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            CharSequence t = i.getCharSequenceExtra(Intent.EXTRA_TEXT);
            if (t == null) return;
            // Welcher Teilen-Eintrag gewaehlt wurde, steht im Namen des Alias (Manifest)
            if (i.getComponent() != null && i.getComponent().getClassName().endsWith(".PlayShare")) {
                synchronized (MainActivity.class) {
                    pendingPlay = t.toString();
                }
            } else {
                put(t.toString());
            }
        } else if (Intent.ACTION_VIEW.equals(action) && i.getDataString() != null) {
            put(i.getDataString());
        }
    }

    /** Wird aus Rust abgefragt; liefert geteilten Text genau einmal. */
    public static synchronized String takeSharedText() {
        String s = pending;
        pending = null;
        return s;
    }

    private static final int PICK_IMPORT = 8;
    private static final int MAX_IMPORT = 4 * 1024 * 1024;
    private static String pendingImport;

    /** Aus Rust: Kanal-Link zur Kanal-ID aufloesen. */
    public static String channelId(String url) {
        return VideoExtractor.channelId(url);
    }

    /** Aus Rust: neueste Videos von der Kanalseite. */
    public static String channelVideos(String id) {
        return VideoExtractor.channelVideos(id);
    }

    /** Aus Rust: YouTube-Kanaele nach Namen suchen. */
    public static String searchChannels(String query) {
        return VideoExtractor.searchChannels(query);
    }

    /** Aus Rust: Abo-Liste (CSV) auswaehlen lassen; der Inhalt kommt ueber takeImport. */
    public static boolean pickImport() {
        final MainActivity a = current;
        if (a == null) return false;
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("*/*"); // CSV hat je nach App verschiedene Typen
                try {
                    a.startActivityForResult(i, PICK_IMPORT);
                } catch (ActivityNotFoundException e) {
                    Toast.makeText(a, "Keine Dateiauswahl gefunden", Toast.LENGTH_LONG).show();
                }
            }
        });
        return true;
    }

    /** Wird aus Rust abgefragt; liefert die gewaehlte Abo-Liste genau einmal. */
    public static synchronized String takeImport() {
        String s = pendingImport;
        pendingImport = null;
        return s;
    }

    private static String pendingScan;

    /** Aus Rust: Kamera zum Einlesen des Kopplungscodes oeffnen. */
    public static boolean scanCode() {
        final MainActivity a = current;
        if (a == null) return false;
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                a.startActivity(new Intent(a, ScanActivity.class));
            }
        });
        return true;
    }

    static synchronized void scanned(String link) {
        pendingScan = link;
    }

    /** Wird aus Rust abgefragt; liefert den gelesenen Kopplungslink genau einmal. */
    public static synchronized String takeScan() {
        String s = pendingScan;
        pendingScan = null;
        return s;
    }

    private void readImport(final Uri uri) {
        // eigener Thread: die Datei kann in der Cloud liegen
        new Thread(new Runnable() {
            @Override
            public void run() {
                String text = "";
                try (java.io.InputStream in = getContentResolver().openInputStream(uri)) {
                    java.io.ByteArrayOutputStream buf = new java.io.ByteArrayOutputStream();
                    byte[] b = new byte[16384];
                    for (int n; in != null && buf.size() <= MAX_IMPORT && (n = in.read(b)) > 0; ) buf.write(b, 0, n);
                    if (buf.size() <= MAX_IMPORT) text = new String(buf.toByteArray(), java.nio.charset.StandardCharsets.UTF_8);
                } catch (Exception e) {
                    android.util.Log.w("FerroDL", "Import: " + e);
                }
                synchronized (MainActivity.class) {
                    pendingImport = text; // leer: Rust meldet "keine Kanaele"
                }
            }
        }).start();
    }

    /** Wird aus Rust abgefragt; liefert einen Link zum sofortigen Abspielen genau einmal. */
    public static synchronized String takePlayText() {
        String s = pendingPlay;
        pendingPlay = null;
        return s;
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == Player.REQUEST) Player.finished(this, result, data);
        if (request == PICK_IMPORT && result == RESULT_OK && data != null && data.getData() != null) readImport(data.getData());
    }

    /**
     * Aus Rust: Stream abspielen, eingebaut oder in der App mpv. Nur mpv versteht die Abspielliste
     * (Schnitte, getrennte Tonspur), deshalb keine App-Auswahl. Rueckgabe: null oder Fehlertext.
     */
    public static String playStream(String url, String title, int position) {
        final MainActivity a = current;
        if (a == null || !visible) return "Bereit, aber FerroDL war nicht im Vordergrund. Bitte noch einmal auf „Abspielen“ tippen.";
        if (!Player.external(a)) {
            DownloadService.streamStarts(false);
            a.runOnUiThread(() -> Player.internal(a, url, title, position));
            return null;
        }
        final Intent v = new Intent(Intent.ACTION_VIEW);
        v.setDataAndType(Uri.parse(url), "video/*");
        v.setPackage("is.xyz.mpv");
        v.putExtra("title", title);
        try {
            a.getPackageManager().getPackageInfo("is.xyz.mpv", 0);
        } catch (android.content.pm.PackageManager.NameNotFoundException e) {
            return "Die App mpv fehlt (mpv-android, z. B. aus F-Droid). Oder schalte in den Einstellungen „Videos in anderer App abspielen“ aus.";
        }
        DownloadService.streamStarts(true);
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    Player.start(a, v, url, position);
                } catch (ActivityNotFoundException e) {
                    Toast.makeText(a, "mpv lässt sich nicht starten", Toast.LENGTH_LONG).show();
                }
            }
        });
        return null;
    }

    /** Aus Rust (Worker-Thread): Video-Link aufloesen, Antwort als JSON (siehe VideoExtractor). */
    public static String videoInfo(String url, String quality) {
        return VideoExtractor.extract(url, quality);
    }

    /** Aus Rust: Hintergrund-Dienst je nach Anzahl laufender Downloads starten/stoppen. */
    public static void updateService(int active, boolean onlyStream, String status, boolean awake) {
        Context c = appContext;
        if (c != null) DownloadService.update(c, active, onlyStream, status, awake);
    }

    /** Aus Rust: Download fertig oder endgueltig fehlgeschlagen. */
    public static void notifyResult(String id, String title, String text, String path, boolean failed) {
        Context c = appContext;
        if (c != null && !visible) DownloadService.notifyResult(c, id, title, text, path, failed);
    }

    /** Aus Rust: Teilen-Menue ueber der sichtbaren Activity oeffnen. */
    public static boolean shareText(final String text) {
        final MainActivity a = current;
        if (a == null) return false;
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent send = new Intent(Intent.ACTION_SEND);
                send.setType("text/plain");
                send.putExtra(Intent.EXTRA_TEXT, text);
                a.startActivity(Intent.createChooser(send, "Link teilen"));
            }
        });
        return true;
    }

    /**
     * Aus Rust: fertigen Download oeffnen, ab position (ms): Videos im eingebauten Player,
     * alles andere mit einer passenden App.
     * Rueckgabe: null bei Erfolg, sonst Fehlertext.
     */
    public static String openFile(final String path, final int position) {
        final MainActivity a = current;
        if (a == null) return "App ist nicht im Vordergrund";
        File f = new File(path);
        if (!f.isFile()) return "Datei nicht gefunden: " + path;
        if (isVideo(f) && !Player.external(a)) {
            a.runOnUiThread(() -> Player.internal(a, path, f.getName(), position));
            return null;
        }
        final Intent v = viewIntent(a, f);
        if (v == null) return "Datei kann nicht geöffnet werden";
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    Player.start(a, v, path, position);
                } catch (ActivityNotFoundException e) {
                    Toast.makeText(a, "Keine App zum Öffnen gefunden (" + v.getType() + ")", Toast.LENGTH_LONG).show();
                }
            }
        });
        return null;
    }

    static boolean isVideo(File f) {
        return FileProvider.mimeOf(f.getName()).startsWith("video/");
    }

    /** Datei lesend freigeben und "Ansehen"-Intent dafuer bauen; null, wenn nicht erlaubt. */
    static Intent viewIntent(Context ctx, File f) {
        Uri uri = FileProvider.allow(ctx, f);
        if (uri == null) return null;
        Intent v = new Intent(Intent.ACTION_VIEW);
        v.setDataAndType(uri, FileProvider.mimeOf(f.getName()));
        v.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        return v;
    }

    /**
     * Aus Rust: Ordner im Dateimanager zeigen. Android hat dafuer keinen festen Standard:
     * zuerst der Ordner-Link des Speicher-Anbieters (System-"Dateien" und viele Dateimanager),
     * sonst das aeltere "resource/folder". Geht nur im gemeinsamen Speicher (nicht Android/data).
     * Rueckgabe: null bei Erfolg, sonst Fehlertext.
     */
    public static String openFolder(String path) {
        final MainActivity a = current;
        if (a == null) return "App ist nicht im Vordergrund";
        String dir, root;
        try {
            dir = new File(path).getCanonicalPath();
            root = Environment.getExternalStorageDirectory().getCanonicalPath();
        } catch (java.io.IOException e) {
            return "Ordner nicht lesbar";
        }
        if (!new File(dir).isDirectory()) return "Ordner nicht gefunden: " + path;
        if (!(dir + "/").startsWith(root + "/")) return "Ordner liegt nicht im gemeinsamen Speicher";
        String rel = dir.length() > root.length() ? dir.substring(root.length() + 1) : "";
        final Uri uri = DocumentsContract.buildDocumentUri(
                "com.android.externalstorage.documents", "primary:" + rel);
        a.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                String[] types = {DocumentsContract.Document.MIME_TYPE_DIR, "resource/folder"};
                for (String t : types) {
                    Intent v = new Intent(Intent.ACTION_VIEW);
                    v.setDataAndType(uri, t);
                    v.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
                    try {
                        a.startActivity(v);
                        return;
                    } catch (ActivityNotFoundException e) {
                        // naechste Variante
                    }
                }
                Toast.makeText(a, "Kein Dateimanager kann Ordner öffnen", Toast.LENGTH_LONG).show();
            }
        });
        return null;
    }
}
