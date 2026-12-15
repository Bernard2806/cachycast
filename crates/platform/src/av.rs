//! AVFoundation: lectura de archivos de vídeo y audio (AVAssetReader).

use crate::capture::pcm_settings;
use crate::cf::{ns, nsdict};
use crate::cm::seconds;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAsset, AVAssetReader, AVAssetReaderAudioMixOutput, AVAssetReaderOutput, AVAssetReaderStatus,
    AVAssetReaderTrackOutput, AVAssetReaderVideoCompositionOutput, AVAssetTrack, AVMediaTypeAudio, AVMediaTypeVideo,
    AVURLAsset, AVVideoComposition,
};
use objc2_core_foundation::{CGAffineTransform, CGSize};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags, CMTimeRange, kCMTimePositiveInfinity};
use objc2_core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL, ns_string};
use std::time::Duration;

fn file_url(path: &str) -> Option<Retained<NSURL>> {
    if path.is_empty() {
        return None;
    }
    Some(NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), false))
}

/// Archivo audiovisual abierto.
pub struct Asset(Retained<AVURLAsset>);

impl Asset {
    pub fn open(path: &str) -> Self {
        objc2::rc::autoreleasepool(|_| {
            let url = file_url(path)
                .or_else(|| NSURL::URLWithString(ns_string!("about:blank")))
                .unwrap_or_else(|| NSURL::fileURLWithPath_isDirectory(ns_string!("/"), true));
            // SAFETY: URL no nula; sin opciones.
            Self(unsafe { AVURLAsset::URLAssetWithURL_options(&url, None) })
        })
    }

    /// Duración en segundos (NaN o 0 si no se conoce).
    pub fn duration_secs(&self) -> f64 {
        // SAFETY: recurso válido; sólo lee.
        objc2::rc::autoreleasepool(|_| seconds(unsafe { self.0.duration() }))
    }

    fn tracks(&self, video: bool) -> Option<Retained<NSArray<AVAssetTrack>>> {
        // SAFETY: constantes inmutables del framework.
        let media = unsafe { if video { AVMediaTypeVideo } else { AVMediaTypeAudio } }?;
        #[allow(deprecated)] // La variante asíncrona no aporta nada en un hilo propio.
        // SAFETY: recurso y tipo de medio válidos.
        let tracks = unsafe { self.0.tracksWithMediaType(media) };
        Some(tracks)
    }

    pub fn has_audio(&self) -> bool {
        objc2::rc::autoreleasepool(|_| self.tracks(false).is_some_and(|t| t.count() > 0))
    }

    /// Tamaño natural y transformación de la primera pista de vídeo.
    pub fn video_geometry(&self) -> Option<(CGSize, CGAffineTransform)> {
        objc2::rc::autoreleasepool(|_| {
            let track = self.tracks(true)?.firstObject()?;
            // SAFETY: pista válida; sólo lee.
            unsafe { Some((track.naturalSize(), track.preferredTransform())) }
        })
    }

    /// Lector desde `start` (posición en el archivo), con imagen sólo si
    /// `with_video` y con el audio en PCM float32 intercalado a `audio_rate`
    /// con `channels` canales. El error explica por qué no se pudo abrir.
    pub fn reader(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<Reader, String> {
        self.reader_with_alpha(start, with_video, audio_rate, channels, false)
    }

    /// Igual que [`Self::reader`], pero decodifica la imagen en BGRA de 32 bits
    /// para conservar el canal alfa (transiciones Stinger ProRes 4444 / HEVC alfa).
    pub fn reader_bgra(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<Reader, String> {
        self.reader_with_alpha(start, with_video, audio_rate, channels, true)
    }

    fn reader_with_alpha(
        &self,
        start: Duration,
        with_video: bool,
        audio_rate: u32,
        channels: u32,
        force_bgra: bool,
    ) -> Result<Reader, String> {
        if !(8_000..=384_000).contains(&audio_rate) || !(1..=32).contains(&channels) {
            return Err("Formato PCM fuera de rango".into());
        }
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: objetos de AVFoundation válidos y recién creados; las claves de
            // los ajustes son las documentadas.
            unsafe {
                let asset: &AVAsset = &self.0;
                let reader = AVAssetReader::assetReaderWithAsset_error(asset)
                    .map_err(|e| format!("AVAssetReader: {}", e.localizedDescription()))?;
                if !start.is_zero() {
                    let micros = i64::try_from(start.as_micros()).map_err(|_| String::from("Posición fuera de rango"))?;
                    let start = CMTime { value: micros, timescale: 1_000_000, flags: CMTimeFlags::Valid, epoch: 0 };
                    reader.setTimeRange(CMTimeRange { start, duration: kCMTimePositiveInfinity });
                }
                let video_tracks = self.tracks(true).ok_or("Sin tipo de medio de vídeo")?;
                let audio_tracks = self.tracks(false).ok_or("Sin tipo de medio de audio")?;

                let video = video_tracks.firstObject().filter(|_| with_video).map(|track| -> Retained<AVAssetReaderOutput> {
                    let surface = NSDictionary::<NSString, AnyObject>::new();
                    let settings = |format: u32| {
                        nsdict(&[
                            (ns(kCVPixelBufferPixelFormatTypeKey), &NSNumber::new_u32(format)),
                            (ns(kCVPixelBufferIOSurfacePropertiesKey), &surface),
                            (ns(kCVPixelBufferMetalCompatibilityKey), &NSNumber::new_bool(true)),
                        ])
                    };
                    let t = track.preferredTransform();
                    let rotated = (t.a, t.b, t.c, t.d) != (1.0, 0.0, 0.0, 1.0);
                    // `setVideoComposition` lanza una excepción (y la app se cierra) si
                    // la composición no tiene tamaño finito o duración de frame positiva,
                    // como en un archivo dañado: entonces se lee la pista sin girar.
                    #[allow(deprecated)]
                    let composition = rotated
                        .then(|| AVVideoComposition::videoCompositionWithPropertiesOfAsset(asset))
                        .filter(|c| {
                            let (size, frame) = (c.renderSize(), c.frameDuration());
                            size.width.is_finite()
                                && size.height.is_finite()
                                && (1.0..=16384.0).contains(&size.width)
                                && (1.0..=16384.0).contains(&size.height)
                                && frame.flags.contains(CMTimeFlags::Valid)
                                && frame.value > 0
                                && frame.timescale > 0
                        });
                    if let Some(composition) = composition {
                        // Vídeo girado (móvil en vertical): la composición aplica la
                        // orientación. Sale en BGRA, el formato que admite sin sorpresas.
                        let output = AVAssetReaderVideoCompositionOutput::assetReaderVideoCompositionOutputWithVideoTracks_videoSettings(
                            &video_tracks,
                            Some(&settings(kCVPixelFormatType_32BGRA)),
                        );
                        output.setVideoComposition(Some(&composition));
                        output.setAlwaysCopiesSampleData(false);
                        Retained::into_super(output)
                    } else {
                        let format = if force_bgra {
                            kCVPixelFormatType_32BGRA
                        } else {
                            // NV12 directo del decodificador: el compositor lo lee sin conversiones.
                            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
                        };
                        let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                            &track,
                            Some(&settings(format)),
                        );
                        output.setAlwaysCopiesSampleData(false);
                        Retained::into_super(output)
                    }
                });
                let audio = (audio_tracks.count() > 0).then(|| -> Retained<AVAssetReaderOutput> {
                    let output = AVAssetReaderAudioMixOutput::assetReaderAudioMixOutputWithAudioTracks_audioSettings(
                        &audio_tracks,
                        Some(&pcm_settings(audio_rate, channels)),
                    );
                    output.setAlwaysCopiesSampleData(false);
                    Retained::into_super(output)
                });
                if video.is_none() && audio.is_none() {
                    return Err("El archivo no tiene pistas de vídeo ni de audio".into());
                }
                for output in video.iter().chain(audio.iter()) {
                    if !reader.canAddOutput(output) {
                        return Err(format!("AVAssetReader no admite la salida de {}", output.mediaType()));
                    }
                    reader.addOutput(output);
                }
                if !reader.startReading() {
                    let error = reader.error().map(|e| e.localizedDescription().to_string()).unwrap_or_default();
                    return Err(format!("No se pudo leer el vídeo: {error}"));
                }
                Ok(Reader { reader, video, audio })
            }
        })
    }
}

/// Una pasada de lectura por el archivo.
pub struct Reader {
    reader: Retained<AVAssetReader>,
    video: Option<Retained<AVAssetReaderOutput>>,
    audio: Option<Retained<AVAssetReaderOutput>>,
}

fn next(reader: &AVAssetReader, output: &Option<Retained<AVAssetReaderOutput>>) -> Option<Retained<CMSampleBuffer>> {
    // SAFETY: `copyNextSampleBuffer` lanza NSInternalInconsistencyException si el
    // lector ya se canceló o falló; se comprueba antes que sigue en `Reading`.
    unsafe {
        if reader.status() != AVAssetReaderStatus::Reading {
            return None;
        }
        output.as_ref()?.copyNextSampleBuffer()
    }
}

impl Reader {
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    /// Siguiente fotograma (`None` al acabar o sin vídeo).
    pub fn next_video(&self) -> Option<Retained<CMSampleBuffer>> {
        next(&self.reader, &self.video)
    }

    /// Siguiente bloque de audio (`None` al acabar o sin audio).
    pub fn next_audio(&self) -> Option<Retained<CMSampleBuffer>> {
        next(&self.reader, &self.audio)
    }

    /// Termina la pasada: cancela la lectura si sigue en curso y devuelve el
    /// error si falló.
    pub fn finish(&self) -> Option<String> {
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: lector válido.
            let status = unsafe { self.reader.status() };
            if status == AVAssetReaderStatus::Failed {
                // SAFETY: lector válido.
                let error = unsafe { self.reader.error() };
                return Some(error.map(|e| e.localizedDescription().to_string()).unwrap_or_default());
            }
            if status == AVAssetReaderStatus::Reading {
                // SAFETY: lector válido.
                unsafe { self.reader.cancelReading() };
            }
            None
        })
    }
}
