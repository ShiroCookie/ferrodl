package dev.ferrodl.app;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Startet den Player: eingebaut (PlayerActivity) oder eine andere App. Eine andere App meldet sich
 * erst beim Schliessen (mpv: "position"/"duration" in Millisekunden; ohne Position ist das Video
 * bis zum Ende gelaufen), der eingebaute Player laufend.
 * Sie wird an eine Datei angehaengt, die Rust einliest: so geht sie auch dann nicht verloren,
 * wenn FerroDL inzwischen beendet wurde.
 */
final class Player {
    static final int REQUEST = 7;
    /** Zuletzt gestartet: Dateipfad oder Stream-Adresse */
    private static String last = "";

    private Player() {}

    private static JSONObject read(Context ctx, String name) {
        try {
            return new JSONObject(new String(Files.readAllBytes(new File(ctx.getFilesDir(), name).toPath()), StandardCharsets.UTF_8));
        } catch (IOException | JSONException e) {
            return new JSONObject(); // noch nichts gespeichert
        }
    }

    /** Einstellung "Videos in anderer App abspielen" */
    static boolean external(Context ctx) {
        return read(ctx, "settings.json").optBoolean("external_player");
    }

    /** So viel laedt der eingebaute Player hoechstens voraus: {MB, Sekunden}; 0 Sekunden = nur die MB zaehlen */
    static int[] cacheLimits(Context ctx) {
        JSONObject s = read(ctx, "settings.json");
        return new int[] {Math.max(16, Math.min(512, s.optInt("cache_mb", 64))), Math.max(0, s.optInt("cache_secs"))};
    }

    /** Gemerkte Stelle einer Datei in Millisekunden */
    static int saved(Context ctx, String path) {
        JSONObject files = read(ctx, "watch.json").optJSONObject("files");
        JSONObject p = files == null ? null : files.optJSONObject(path);
        return p == null ? 0 : p.optInt("pos");
    }

    /** `key`: Dateipfad oder Stream-Adresse */
    static void internal(Activity a, String key, String title, int position) {
        a.startActivity(new Intent(a, PlayerActivity.class).putExtra(PlayerActivity.KEY, key)
                .putExtra(PlayerActivity.TITLE, title).putExtra(PlayerActivity.POSITION, position));
    }

    static void start(Activity a, Intent v, String key, int position) {
        if (position > 0) v.putExtra("position", position);
        last = key;
        a.startActivityForResult(v, REQUEST);
    }

    static void finished(Context ctx, int result, Intent data) {
        // Apps ohne Rueckmeldung liefern CANCELED ohne Daten: dann nichts merken
        boolean known = data != null && data.hasExtra("position");
        if (!known && (result != Activity.RESULT_OK || data == null)) return;
        String key = last;
        if (data.getData() != null) {
            // eigener content://-Link: Pfad steht im zweiten Teil (siehe FileProvider)
            java.util.List<String> seg = data.getData().getPathSegments();
            boolean file = FileProvider.AUTHORITY.equals(data.getData().getAuthority()) && seg.size() == 2;
            key = file ? seg.get(1) : data.getDataString();
        }
        report(ctx, key, known ? data.getIntExtra("position", 0) : -1, data.getIntExtra("duration", 0), true);
    }

    /**
     * `pos` < 0: zu Ende gesehen. `duration` < 0: nie angefangen, Gemerktes bleibt stehen.
     * `last` = false: laeuft noch (Zeile beginnt mit "~").
     */
    static void report(Context ctx, String key, long pos, long duration, boolean last) {
        String line = (last ? "" : "~") + pos + "\t" + duration + "\t" + key.replace('\n', ' ') + "\n";
        try (FileOutputStream o = new FileOutputStream(new File(ctx.getFilesDir(), "player_results.txt"), true)) {
            o.write(line.getBytes(StandardCharsets.UTF_8));
        } catch (IOException e) {
            android.util.Log.w("FerroDL", "Position nicht gespeichert: " + e);
        }
    }
}
