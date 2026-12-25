package dev.ferrodl.app;

import org.schabi.newpipe.extractor.MediaFormat;
import org.schabi.newpipe.extractor.NewPipe;
import org.schabi.newpipe.extractor.StreamingService;
import org.schabi.newpipe.extractor.downloader.Downloader;
import org.schabi.newpipe.extractor.downloader.Request;
import org.schabi.newpipe.extractor.downloader.Response;
import org.schabi.newpipe.extractor.exceptions.ReCaptchaException;
import org.schabi.newpipe.extractor.localization.ContentCountry;
import org.schabi.newpipe.extractor.localization.Localization;
import org.schabi.newpipe.extractor.stream.AudioStream;
import org.schabi.newpipe.extractor.stream.AudioTrackType;
import org.schabi.newpipe.extractor.stream.DeliveryMethod;
import org.schabi.newpipe.extractor.stream.Stream;
import org.schabi.newpipe.extractor.stream.StreamInfo;
import org.schabi.newpipe.extractor.stream.VideoStream;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.zip.GZIPInputStream;

/**
 * Video-Links (YouTube & Co.) ueber NewPipeExtractor aufloesen: Titel, Dauer und die
 * passenden Stream-URLs. Antwort als JSON, damit die Rust-Seite nur einen String bekommt.
 *
 * Android: aus Rust per JNI (MainActivity.videoInfo). Desktop-Test:
 * java -cp ... dev.ferrodl.app.VideoExtractor URL [QUALITAET]
 */
public final class VideoExtractor {
    static final String USER_AGENT =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
    private static boolean initialized;

    private VideoExtractor() {}

    private static synchronized void init() {
        if (initialized) return;
        NewPipe.init(new HttpDownloader(), new Localization("de", "DE"), new ContentCountry("DE"));
        initialized = true;
    }

    public static void main(String[] args) {
        new java.io.PrintStream(new java.io.FileOutputStream(java.io.FileDescriptor.out), true,
                StandardCharsets.UTF_8).println(args.length > 1 && args[1].equals("channel")
                ? channelId(args[0]) : args.length > 1 && args[1].equals("search")
                ? searchChannels(args[0]) : args.length > 1 && args[1].equals("videos")
                ? channelVideos(args[0]) : extract(args[0], args.length > 1 ? args[1] : "best"));
    }

    /** Kanal-ID ("UC...") zu einem YouTube-Kanal-Link. Ergebnis: {"id":"..."} oder {"error":"..."} */
    public static String channelId(String url) {
        try {
            init();
            org.schabi.newpipe.extractor.channel.ChannelExtractor c =
                    org.schabi.newpipe.extractor.ServiceList.YouTube.getChannelExtractor(url);
            c.fetchPage();
            return "{\"id\":" + quote(c.getId()) + "}";
        } catch (Throwable e) {
            return error(false, e.getMessage() != null ? e.getMessage() : e.getClass().getSimpleName());
        }
    }

    /**
     * YouTube-Kanaele nach Namen suchen (erste Ergebnisseite).
     * Ergebnis: {"channels":[{"url","name","subscribers","verified"}]} oder {"error":"..."}
     */
    public static String searchChannels(String query) {
        try {
            init();
            org.schabi.newpipe.extractor.search.SearchExtractor s =
                    org.schabi.newpipe.extractor.ServiceList.YouTube.getSearchExtractor(
                            query, java.util.Collections.singletonList("channels"), "");
            s.fetchPage();
            StringBuilder w = new StringBuilder("{\"channels\":[");
            for (org.schabi.newpipe.extractor.InfoItem i : s.getInitialPage().getItems()) {
                if (!(i instanceof org.schabi.newpipe.extractor.channel.ChannelInfoItem)) continue;
                org.schabi.newpipe.extractor.channel.ChannelInfoItem c =
                        (org.schabi.newpipe.extractor.channel.ChannelInfoItem) i;
                if (w.charAt(w.length() - 1) == '}') w.append(',');
                w.append("{\"url\":").append(quote(c.getUrl()));
                field(w, "name", c.getName());
                w.append(",\"subscribers\":").append(c.getSubscriberCount())
                        .append(",\"verified\":").append(c.isVerified()).append('}');
            }
            return w.append("]}").toString();
        } catch (org.schabi.newpipe.extractor.search.SearchExtractor.NothingFoundException e) {
            return "{\"channels\":[]}";
        } catch (Throwable e) {
            return error(false, e.getMessage() != null ? e.getMessage() : e.getClass().getSimpleName());
        }
    }

    /** So viele Videos wie im RSS-Feed: aeltere wuerden sonst als neu gelten */
    private static final int CHANNEL_VIDEOS = 15;

    /**
     * Neueste Videos von der Kanalseite (Tab "Videos"), falls der RSS-Feed streikt. YouTube nennt
     * dort nur ungefaehre Zeiten ("vor 2 Tagen").
     * Ergebnis: {"name":"...","videos":[{"url","title","published"}]} oder {"error":"..."}
     */
    public static String channelVideos(String id) {
        try {
            init();
            org.schabi.newpipe.extractor.channel.tabs.ChannelTabExtractor t =
                    org.schabi.newpipe.extractor.ServiceList.YouTube.getChannelTabExtractorFromId(
                            "channel/" + id, org.schabi.newpipe.extractor.channel.tabs.ChannelTabs.VIDEOS);
            t.fetchPage();
            String name = "";
            int n = 0;
            StringBuilder w = new StringBuilder("{\"videos\":[");
            for (org.schabi.newpipe.extractor.InfoItem i : t.getInitialPage().getItems()) {
                if (!(i instanceof org.schabi.newpipe.extractor.stream.StreamInfoItem)) continue;
                if (++n > CHANNEL_VIDEOS) break;
                org.schabi.newpipe.extractor.stream.StreamInfoItem v =
                        (org.schabi.newpipe.extractor.stream.StreamInfoItem) i;
                if (name.isEmpty() && v.getUploaderName() != null) name = v.getUploaderName();
                // angekuendigte Premieren haben kein Datum, Mitglieder-Videos stehen auch nicht im Feed
                if (v.getUploadDate() == null || v.getContentAvailability()
                        == org.schabi.newpipe.extractor.stream.ContentAvailability.MEMBERSHIP) continue;
                if (w.charAt(w.length() - 1) == '}') w.append(',');
                w.append("{\"url\":").append(quote(v.getUrl()));
                field(w, "title", v.getName());
                w.append(",\"published\":").append(v.getUploadDate().getInstant().getEpochSecond()).append('}');
            }
            w.append(']');
            field(w, "name", name);
            return w.append('}').toString();
        } catch (Throwable e) {
            return error(false, e.getMessage() != null ? e.getMessage() : e.getClass().getSimpleName());
        }
    }

    /**
     * quality: best | 2160 | 1440 | 1080 | 720 | 480 | audio | mp3
     * Ergebnis: {"ok":true,...} oder {"ok":false,"unsupported":bool,"error":"..."}
     */
    public static String extract(String url, String quality) {
        StreamingService service;
        try {
            init();
            service = NewPipe.getServiceByUrl(url);
            if (service.getLinkTypeByUrl(url) != StreamingService.LinkType.STREAM) {
                return error(true, "Kein einzelnes Video");
            }
        } catch (Throwable e) {
            return error(true, "Kein unterstützter Video-Link");
        }
        try {
            StreamInfo info = StreamInfo.getInfo(service, url);
            boolean audioOnly = quality.equals("audio") || quality.equals("mp3");
            int maxHeight = 0;
            try {
                maxHeight = Integer.parseInt(quality);
            } catch (NumberFormatException ignored) {
            }

            VideoStream video = null;
            AudioStream audio = pickAudio(info.getAudioStreams());
            if (!audioOnly) {
                video = pickVideo(info.getVideoOnlyStreams(), maxHeight);
                VideoStream muxed = pickVideo(info.getVideoStreams(), maxHeight);
                // getrennte Streams nur, wenn es eine Tonspur dazu gibt und sie besser sind
                if (video == null || audio == null
                        || (muxed != null && muxed.getHeight() >= video.getHeight())) {
                    video = muxed;
                    audio = null;
                }
                if (video == null) {
                    return error(false, "Kein ladbarer Video-Stream gefunden"
                            + (info.getHlsUrl().isEmpty() ? "" : " (nur HLS, z. B. Livestream)"));
                }
            } else if (audio == null) {
                return error(false, "Kein ladbarer Audio-Stream gefunden");
            }

            StringBuilder w = new StringBuilder("{\"ok\":true");
            field(w, "service", service.getServiceInfo().getName());
            field(w, "id", info.getId());
            field(w, "title", info.getName());
            field(w, "uploader", info.getUploaderName());
            w.append(",\"duration\":").append(info.getDuration());
            field(w, "user_agent", streamUserAgent(service));
            w.append(",\"streams\":[");
            if (video != null) {
                writeStream(w, video.isVideoOnly() ? "video" : "muxed", video,
                        video.getResolution() + (video.getFps() > 30 ? " " + video.getFps() + "fps" : "")
                                + " " + shortCodec(video.getCodec()));
            }
            if (audio != null) {
                writeStream(w, "audio", audio,
                        (audio.getAverageBitrate() > 0 ? audio.getAverageBitrate() + " kbit/s " : "")
                                + shortCodec(audio.getCodec()));
            }
            return w.append("]}").toString();
        } catch (Throwable e) {
            String msg = e.getClass().getSimpleName()
                    + (e.getMessage() != null ? ": " + e.getMessage() : "");
            return error(false, msg);
        }
    }

    /**
     * googlevideo erwartet beim Laden den User-Agent des YouTube-Clients, fuer den
     * NewPipe die Stream-URLs geholt hat (derzeit visionOS).
     */
    private static String streamUserAgent(StreamingService service) {
        if (service == org.schabi.newpipe.extractor.ServiceList.YouTube) {
            try {
                return org.schabi.newpipe.extractor.services.youtube.YoutubeParsingHelper
                        .getVisionOsUserAgent(NewPipe.getPreferredLocalization());
            } catch (Throwable ignored) {
            }
        }
        return USER_AGENT;
    }

    private static void writeStream(StringBuilder w, String kind, Stream s, String label) {
        MediaFormat f = s.getFormat();
        if (w.charAt(w.length() - 1) == '}') w.append(',');
        w.append("{\"kind\":").append(quote(kind));
        field(w, "url", s.getContent());
        field(w, "ext", f != null ? f.getSuffix() : "bin");
        field(w, "label", label.trim());
        w.append('}');
    }

    private static void field(StringBuilder w, String key, String value) {
        w.append(',').append(quote(key)).append(':').append(quote(value == null ? "" : value));
    }

    /** JSON-String mit Escapes */
    static String quote(String s) {
        StringBuilder b = new StringBuilder(s.length() + 2).append('"');
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"': b.append("\\\""); break;
                case '\\': b.append("\\\\"); break;
                case '\n': b.append("\\n"); break;
                case '\r': b.append("\\r"); break;
                case '\t': b.append("\\t"); break;
                default:
                    if (c < 0x20) b.append(String.format("\\u%04x", (int) c));
                    else b.append(c);
            }
        }
        return b.append('"').toString();
    }

    private static boolean usable(Stream s) {
        return s.isUrl() && s.getDeliveryMethod() == DeliveryMethod.PROGRESSIVE_HTTP;
    }

    /** Codec-Vorrang bei gleicher Aufloesung: VP9, AV1, H.264 (VP9 spielt fast jedes Handy) */
    private static int codecRank(String codec) {
        if (codec == null) return 0;
        if (codec.startsWith("vp9") || codec.startsWith("vp09")) return 3;
        if (codec.startsWith("av01")) return 2;
        if (codec.startsWith("avc1")) return 1;
        return 0;
    }

    private static VideoStream pickVideo(List<VideoStream> list, int maxHeight) {
        VideoStream best = null;
        for (VideoStream v : list) {
            if (!usable(v)) continue;
            if (maxHeight > 0 && v.getHeight() > maxHeight) continue;
            if (best == null || better(v, best)) best = v;
        }
        return best;
    }

    private static boolean better(VideoStream a, VideoStream b) {
        if (a.getHeight() != b.getHeight()) return a.getHeight() > b.getHeight();
        if (a.getFps() != b.getFps()) return a.getFps() > b.getFps();
        int ca = codecRank(a.getCodec()), cb = codecRank(b.getCodec());
        if (ca != cb) return ca > cb;
        return a.getBitrate() > b.getBitrate();
    }

    private static AudioStream pickAudio(List<AudioStream> list) {
        AudioStream best = null;
        for (AudioStream a : list) {
            if (!usable(a)) continue;
            if (best == null || betterAudio(a, best)) best = a;
        }
        return best;
    }

    private static boolean betterAudio(AudioStream a, AudioStream b) {
        // Originalton vor Synchronfassungen
        boolean oa = a.getAudioTrackType() == null || a.getAudioTrackType() == AudioTrackType.ORIGINAL;
        boolean ob = b.getAudioTrackType() == null || b.getAudioTrackType() == AudioTrackType.ORIGINAL;
        if (oa != ob) return oa;
        return a.getAverageBitrate() > b.getAverageBitrate();
    }

    private static String shortCodec(String c) {
        if (c == null) return "";
        int dot = c.indexOf('.');
        return dot > 0 ? c.substring(0, dot) : c;
    }

    private static String error(boolean unsupported, String msg) {
        return "{\"ok\":false,\"unsupported\":" + unsupported + ",\"error\":" + quote(msg) + "}";
    }

    /** Minimaler HTTP-Client fuer NewPipe (HttpURLConnection, keine Zusatzbibliothek). */
    static final class HttpDownloader extends Downloader {
        @Override
        public Response execute(Request request) throws IOException, ReCaptchaException {
            HttpURLConnection c = (HttpURLConnection) new URL(request.url()).openConnection();
            c.setConnectTimeout(20000);
            c.setReadTimeout(30000);
            c.setInstanceFollowRedirects(true);
            c.setRequestMethod(request.httpMethod());
            c.setRequestProperty("User-Agent", USER_AGENT);
            c.setRequestProperty("Accept-Encoding", "gzip");
            for (Map.Entry<String, List<String>> h : request.headers().entrySet()) {
                c.setRequestProperty(h.getKey(), String.join(", ", h.getValue()));
            }
            byte[] data = request.dataToSend();
            if (data != null) {
                c.setDoOutput(true);
                try (OutputStream o = c.getOutputStream()) {
                    o.write(data);
                }
            }
            int code = c.getResponseCode();
            if (code == 429) {
                c.disconnect();
                throw new ReCaptchaException("YouTube verlangt eine Bestätigung (zu viele Anfragen)", request.url());
            }
            InputStream in = code >= 400 ? c.getErrorStream() : c.getInputStream();
            String body = "";
            if (in != null) {
                if ("gzip".equalsIgnoreCase(c.getContentEncoding())) in = new GZIPInputStream(in);
                ByteArrayOutputStream buf = new ByteArrayOutputStream();
                byte[] b = new byte[16384];
                for (int n; (n = in.read(b)) > 0; ) buf.write(b, 0, n);
                in.close();
                body = new String(buf.toByteArray(), StandardCharsets.UTF_8);
            }
            Map<String, List<String>> headers = new java.util.HashMap<>();
            for (Map.Entry<String, List<String>> h : c.getHeaderFields().entrySet()) {
                if (h.getKey() != null) headers.put(h.getKey(), new ArrayList<>(h.getValue()));
            }
            String latest = c.getURL().toString();
            String message = c.getResponseMessage();
            c.disconnect();
            return new Response(code, message, headers, body, latest);
        }
    }
}
