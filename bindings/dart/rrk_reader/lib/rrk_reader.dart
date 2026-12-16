// rrk_reader：Rust 阅读内核的 Dart 封装（手写 dart:ffi，直绑 C ABI）。
//
// 桥接口径（方案 §5）：
// - 句柄化：书 = u64 句柄；结构化数据走 JSON 缓冲，正文走原始 UTF-8 缓冲；
// - 错误传递：函数返回错误码（0=成功），详情经 rrk_last_error 取；
// - 资源释放：内核分配的缓冲由本封装自动 free，RrkBook.close() 必调（有 Finalizer 兜底）。

import 'dart:convert';
import 'dart:ffi';
import 'dart:io' show Platform;
import 'dart:isolate';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

/// ABI 版本（与 rrk-ffi 的 RRK_ABI_VERSION 对齐，启动校验）。
/// v8 = rrk_last_error_code / rrk_content_cache_*（issue #11、#12）；
/// v9 = blocks JSON 改部件流（文本区间+图片 key，不再内嵌正文）等接入面扩充；
/// v10 = rrk_load_headings（issue #13：章标题块轻量出口）；
/// v11 = rrk_layout_cancel_book（按书取消；并发契约加固 + hit_test 精度）；
/// v12 = rrk_open_bytes（内存开书）/ rrk_open_index_cache_configure
///       （open 索引缓存独立开关）/ rrk_cache_set_disk_limit（磁盘配额）；
/// v13 = 排版参数句柄化（rrk_style_* / rrk_viewport_*）：四个排版出口签名改为
///       只接 (style, viewport) 句柄；另加段落语义角色（blocks JSON 增 role 字段）；
/// v14 = 样式扩展（段落间距/字间距/页边距 setter）+ 字体字节注册 +
///       选区矩形 `rectsForRange` + hit_test 增 link/image 命中 +
///       pages JSON 增 images / 行内样式位。
const int kRrkAbiVersion = 15;

/// 内核错误（错误码语义见 rrk_model::RrkErrorKind）。
class RrkException implements Exception {
  RrkException(this.code, this.message);
  final int code;
  final String message;
  @override
  String toString() => 'RrkException($code): $message';
}

// ---------------------------------------------------------------------------
// C ABI 绑定
// ---------------------------------------------------------------------------

typedef _OpenNative = Uint64 Function(Pointer<Utf8>, IntPtr);
typedef _OpenDart = int Function(Pointer<Utf8>, int);
// ABI 12：内存开书（数据 + 可选文件名）
typedef _OpenBytesNative = Uint64 Function(
    Pointer<Uint8>, IntPtr, Pointer<Utf8>, IntPtr);
typedef _OpenBytesDart = int Function(
    Pointer<Uint8>, int, Pointer<Utf8>, int);
// ABI 12：open 索引缓存独立开关
typedef _OpenIndexCfgNative = Uint32 Function(Pointer<Utf8>, IntPtr);
typedef _OpenIndexCfgDart = int Function(Pointer<Utf8>, int);
// ABI 12：磁盘配额
typedef _DiskLimitNative = Uint32 Function(Uint64);
typedef _DiskLimitDart = int Function(int);
typedef _CloseNative = Uint32 Function(Uint64);
typedef _CloseDart = int Function(int);
typedef _QueryNative = Uint32 Function(Uint64, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _QueryDart = int Function(int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ErrorNative = Uint32 Function(Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ErrorDart = int Function(Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ErrorCodeNative = Uint32 Function();
typedef _ErrorCodeDart = int Function();
typedef _ProgressNative = Uint32 Function(Uint64, Uint32, Uint32, Pointer<Float>);
typedef _ProgressDart = int Function(int, int, int, Pointer<Float>);
typedef _LocateNative = Uint32 Function(Uint64, Float, Pointer<Uint32>, Pointer<Uint32>);
typedef _LocateDart = int Function(int, double, Pointer<Uint32>, Pointer<Uint32>);
typedef _MapOffsetsNative = Uint32 Function(
    Uint64, Uint32, Uint32, Pointer<Uint32>, IntPtr, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _MapOffsetsDart = int Function(
    int, int, int, Pointer<Uint32>, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _SliceNative = Uint32 Function(
    Uint64, Uint32, Uint32, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _SliceDart = int Function(
    int, int, int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _HeadingsNative = Uint32 Function(
    Uint64, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _HeadingsDart = int Function(
    int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ThumbNative = Uint32 Function(Pointer<Uint8>, IntPtr, Uint32,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Uint32>, Pointer<Uint32>);
typedef _ThumbDart = int Function(Pointer<Uint8>, int, int,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Uint32>, Pointer<Uint32>);
typedef _SearchChapterNative = Uint32 Function(Uint64, Uint32, Pointer<Utf8>, IntPtr,
    Uint32, Uint32, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _SearchChapterDart = int Function(int, int, Pointer<Utf8>, int, int, int, int,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
// ABI 13：排版参数句柄化——四个排版出口只接 (style, viewport) 两个句柄。
typedef _PagesNative = Uint32 Function(Uint64, Uint32, Uint64, Uint64,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _PagesDart = int Function(int, int, int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _PageAtNative = Uint32 Function(Uint64, Uint32, Uint32, Uint64, Uint64, Pointer<Uint32>);
typedef _PageAtDart = int Function(int, int, int, int, int, Pointer<Uint32>);
typedef _HitNative = Uint32 Function(Uint64, Uint32, Uint32, Float, Float, Uint64, Uint64,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _HitDart = int Function(int, int, int, double, double, int, int,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _PrefetchNative = Uint32 Function(Uint64, Uint32, Uint64, Uint64);
typedef _PrefetchDart = int Function(int, int, int, int);
typedef _StyleCreateNative = Uint64 Function(Pointer<Utf8>, IntPtr, Float, Float, Float, Uint32);
typedef _StyleCreateDart = int Function(Pointer<Utf8>, int, double, double, double, int);
typedef _StyleDestroyNative = Uint32 Function(Uint64);
typedef _StyleDestroyDart = int Function(int);
typedef _StyleSetFontFamilyNative = Uint32 Function(Uint64, Pointer<Utf8>, IntPtr);
typedef _StyleSetFontFamilyDart = int Function(int, Pointer<Utf8>, int);
typedef _StyleSetFontSizeNative = Uint32 Function(Uint64, Float);
typedef _StyleSetFontSizeDart = int Function(int, double);
typedef _StyleSetLineHeightNative = Uint32 Function(Uint64, Float);
typedef _StyleSetLineHeightDart = int Function(int, double);
typedef _StyleSetIndentNative = Uint32 Function(Uint64, Float);
typedef _StyleSetIndentDart = int Function(int, double);
typedef _StyleSetAlignNative = Uint32 Function(Uint64, Uint32);
typedef _StyleSetAlignDart = int Function(int, int);
// ABI 14：样式扩展
typedef _StyleSetF32Native = Uint32 Function(Uint64, Float);
typedef _StyleSetF32Dart = int Function(int, double);
typedef _StyleSetPaddingNative = Uint32 Function(Uint64, Float, Float, Float, Float);
typedef _StyleSetPaddingDart = int Function(int, double, double, double, double);
typedef _FontRegisterNative = Uint32 Function(Pointer<Uint8>, IntPtr);
typedef _FontRegisterDart = int Function(Pointer<Uint8>, int);
typedef _RectsNative = Uint32 Function(Uint64, Uint32, Uint32, Uint32, Uint32, Uint64, Uint64,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _RectsDart = int Function(int, int, int, int, int, int, int,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ViewportCreateNative = Uint64 Function(Float, Float, Float);
typedef _ViewportCreateDart = int Function(double, double, double);
typedef _ViewportDestroyNative = Uint32 Function(Uint64);
typedef _ViewportDestroyDart = int Function(int);
typedef _ViewportSetSizeNative = Uint32 Function(Uint64, Float, Float);
typedef _ViewportSetSizeDart = int Function(int, double, double);
typedef _ViewportSetDprNative = Uint32 Function(Uint64, Float);
typedef _ViewportSetDprDart = int Function(int, double);
typedef _CacheCfgNative = Uint32 Function(Pointer<Utf8>, IntPtr, IntPtr);
typedef _CacheCfgDart = int Function(Pointer<Utf8>, int, int);
typedef _RenderNative = Uint32 Function(
    Uint64, Uint32, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Uint32>, Pointer<Uint32>);
typedef _RenderDart = int Function(
    int, int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Uint32>, Pointer<Uint32>);
typedef _LoadChapterNative = Uint32 Function(
    Uint64, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Pointer<Uint8>>, Pointer<IntPtr>,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _LoadChapterDart = int Function(
    int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Pointer<Uint8>>, Pointer<IntPtr>,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _BufFreeNative = Void Function(Pointer<Uint8>, IntPtr);
typedef _BufFreeDart = void Function(Pointer<Uint8>, int);
typedef _AbiNative = Uint32 Function();
typedef _AbiDart = int Function();
typedef _BookKindNative = Uint32 Function(Uint64);
typedef _BookKindDart = int Function(int);
typedef _PageCountNative = Uint32 Function(Uint64, Pointer<Uint32>);
typedef _PageCountDart = int Function(int, Pointer<Uint32>);
typedef _LoadPageNative = Uint32 Function(
    Uint64, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _LoadPageDart = int Function(
    int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _LoadResourceNative = Uint32 Function(
    Uint64, Pointer<Utf8>, IntPtr, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _LoadResourceDart = int Function(
    int, Pointer<Utf8>, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ImageDimNative = Uint32 Function(
    Pointer<Uint8>, IntPtr, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _ImageDimDart = int Function(
    Pointer<Uint8>, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _PngBgraNative = Uint32 Function(Uint32, Uint32, IntPtr, Pointer<Uint8>, IntPtr,
    Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _PngBgraDart = int Function(int, int, int, Pointer<Uint8>, int, Pointer<Pointer<Uint8>>,
    Pointer<IntPtr>);
typedef _SearchOpenNative = Uint64 Function(Uint64, Pointer<Utf8>, IntPtr, Uint32, Uint32);
typedef _SearchOpenDart = int Function(int, Pointer<Utf8>, int, int, int);
typedef _SearchNextNative = Uint32 Function(Uint64, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _SearchNextDart = int Function(int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _IdNative = Uint32 Function(Uint64);
typedef _IdDart = int Function(int);
typedef _HandleToIdNative = Uint64 Function(Uint64);
typedef _HandleToIdDart = int Function(int);
typedef _Bm25LoadNative = Uint64 Function(Pointer<Uint8>, IntPtr);
typedef _Bm25LoadDart = int Function(Pointer<Uint8>, int);
typedef _StepNative = Uint32 Function(Uint64, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _StepDart = int Function(int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _PullNative = Uint32 Function(
    Uint64, Uint64, IntPtr, Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Uint64>);
typedef _PullDart = int Function(
    int, int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>, Pointer<Uint64>);
typedef _Bm25QueryNative = Uint32 Function(
    Uint64, Pointer<Utf8>, IntPtr, Uint32, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);
typedef _Bm25QueryDart = int Function(
    int, Pointer<Utf8>, int, int, Pointer<Pointer<Uint8>>, Pointer<IntPtr>);

class _Bindings {
  _Bindings(DynamicLibrary lib)
      : open = lib.lookupFunction<_OpenNative, _OpenDart>('rrk_open'),
        openBytes =
            lib.lookupFunction<_OpenBytesNative, _OpenBytesDart>('rrk_open_bytes'),
        openIndexCacheConfigure =
            lib.lookupFunction<_OpenIndexCfgNative, _OpenIndexCfgDart>(
                'rrk_open_index_cache_configure'),
        setDiskLimit = lib.lookupFunction<_DiskLimitNative, _DiskLimitDart>(
            'rrk_cache_set_disk_limit'),
        close = lib.lookupFunction<_CloseNative, _CloseDart>('rrk_close'),
        metaJson = lib.lookupFunction<_QueryNative, _QueryDart>('rrk_meta_json'),
        tocJson = lib.lookupFunction<_QueryNative, _QueryDart>('rrk_toc_json'),
        chaptersJson = lib.lookupFunction<_QueryNative, _QueryDart>('rrk_chapters_json'),
        cover = lib.lookupFunction<_QueryNative, _QueryDart>('rrk_cover'),
        lastError = lib.lookupFunction<_ErrorNative, _ErrorDart>('rrk_last_error'),
        lastErrorCode = lib.lookupFunction<_ErrorCodeNative, _ErrorCodeDart>('rrk_last_error_code'),
        contentCacheConfigure =
            lib.lookupFunction<_CacheCfgNative, _CacheCfgDart>('rrk_content_cache_configure'),
        contentCacheStats =
            lib.lookupFunction<_ErrorNative, _ErrorDart>('rrk_content_cache_stats'),
        progressOf =
            lib.lookupFunction<_ProgressNative, _ProgressDart>('rrk_progress_of'),
        locate = lib.lookupFunction<_LocateNative, _LocateDart>('rrk_locate'),
        mapOffsets =
            lib.lookupFunction<_MapOffsetsNative, _MapOffsetsDart>('rrk_map_offsets'),
        sliceText = lib.lookupFunction<_SliceNative, _SliceDart>('rrk_slice_text'),
        loadHeadings =
            lib.lookupFunction<_HeadingsNative, _HeadingsDart>('rrk_load_headings'),
        imageThumbnail =
            lib.lookupFunction<_ThumbNative, _ThumbDart>('rrk_image_thumbnail'),
        searchChapter = lib.lookupFunction<_SearchChapterNative, _SearchChapterDart>(
            'rrk_search_chapter'),
        layoutCancel =
            lib.lookupFunction<_ErrorCodeNative, _ErrorCodeDart>('rrk_layout_cancel'),
        stats = lib.lookupFunction<_ErrorNative, _ErrorDart>('rrk_stats'),
        loadChapter =
            lib.lookupFunction<_LoadChapterNative, _LoadChapterDart>('rrk_load_chapter'),
        pagesJson = lib.lookupFunction<_PagesNative, _PagesDart>('rrk_pages_json'),
        pageAt = lib.lookupFunction<_PageAtNative, _PageAtDart>('rrk_page_at'),
        hitTest = lib.lookupFunction<_HitNative, _HitDart>('rrk_hit_test'),
        prefetch = lib.lookupFunction<_PrefetchNative, _PrefetchDart>('rrk_prefetch'),
        styleCreate = lib.lookupFunction<_StyleCreateNative, _StyleCreateDart>('rrk_style_create'),
        styleDestroy = lib.lookupFunction<_StyleDestroyNative, _StyleDestroyDart>('rrk_style_destroy'),
        styleSetFontFamily = lib.lookupFunction<_StyleSetFontFamilyNative, _StyleSetFontFamilyDart>(
            'rrk_style_set_font_family'),
        styleSetFontSize =
            lib.lookupFunction<_StyleSetFontSizeNative, _StyleSetFontSizeDart>('rrk_style_set_font_size'),
        styleSetLineHeight = lib.lookupFunction<_StyleSetLineHeightNative, _StyleSetLineHeightDart>(
            'rrk_style_set_line_height'),
        styleSetParaIndentEm = lib.lookupFunction<_StyleSetIndentNative, _StyleSetIndentDart>(
            'rrk_style_set_para_indent_em'),
        styleSetAlign =
            lib.lookupFunction<_StyleSetAlignNative, _StyleSetAlignDart>('rrk_style_set_align'),
        styleSetParaSpacingEm = lib.lookupFunction<_StyleSetF32Native, _StyleSetF32Dart>(
            'rrk_style_set_para_spacing_em'),
        styleSetLetterSpacing = lib.lookupFunction<_StyleSetF32Native, _StyleSetF32Dart>(
            'rrk_style_set_letter_spacing'),
        styleSetPagePadding = lib.lookupFunction<_StyleSetPaddingNative, _StyleSetPaddingDart>(
            'rrk_style_set_page_padding'),
        registerFontBytes =
            lib.lookupFunction<_FontRegisterNative, _FontRegisterDart>('rrk_register_font_bytes'),
        rectsForRange =
            lib.lookupFunction<_RectsNative, _RectsDart>('rrk_rects_for_range'),
        viewportCreate =
            lib.lookupFunction<_ViewportCreateNative, _ViewportCreateDart>('rrk_viewport_create'),
        viewportDestroy =
            lib.lookupFunction<_ViewportDestroyNative, _ViewportDestroyDart>('rrk_viewport_destroy'),
        viewportSetSize =
            lib.lookupFunction<_ViewportSetSizeNative, _ViewportSetSizeDart>('rrk_viewport_set_size'),
        viewportSetDpr =
            lib.lookupFunction<_ViewportSetDprNative, _ViewportSetDprDart>('rrk_viewport_set_dpr'),
        cacheConfigure =
            lib.lookupFunction<_CacheCfgNative, _CacheCfgDart>('rrk_cache_configure'),
        renderPage = lib.lookupFunction<_RenderNative, _RenderDart>('rrk_render_page'),
        bufFree = lib.lookupFunction<_BufFreeNative, _BufFreeDart>('rrk_buf_free'),
        abiVersion = lib.lookupFunction<_AbiNative, _AbiDart>('rrk_abi_version'),
        bookKind = lib.lookupFunction<_BookKindNative, _BookKindDart>('rrk_book_kind'),
        pageCount = lib.lookupFunction<_PageCountNative, _PageCountDart>('rrk_page_count'),
        loadPage = lib.lookupFunction<_LoadPageNative, _LoadPageDart>('rrk_load_page_json'),
        loadResource =
            lib.lookupFunction<_LoadResourceNative, _LoadResourceDart>('rrk_load_resource'),
        imageDimensions =
            lib.lookupFunction<_ImageDimNative, _ImageDimDart>('rrk_image_dimensions'),
        encodePngBgra =
            lib.lookupFunction<_PngBgraNative, _PngBgraDart>('rrk_encode_png_bgra'),
        searchOpen = lib.lookupFunction<_SearchOpenNative, _SearchOpenDart>('rrk_search_open'),
        searchNext = lib.lookupFunction<_SearchNextNative, _SearchNextDart>('rrk_search_next'),
        searchCancel = lib.lookupFunction<_IdNative, _IdDart>('rrk_search_cancel'),
        bm25Open = lib.lookupFunction<_HandleToIdNative, _HandleToIdDart>('rrk_bm25_open'),
        bm25Load = lib.lookupFunction<_Bm25LoadNative, _Bm25LoadDart>('rrk_bm25_load'),
        bm25Step = lib.lookupFunction<_StepNative, _StepDart>('rrk_bm25_step'),
        bm25Pull = lib.lookupFunction<_PullNative, _PullDart>('rrk_bm25_pull'),
        bm25Query = lib.lookupFunction<_Bm25QueryNative, _Bm25QueryDart>('rrk_bm25_query'),
        bm25Close = lib.lookupFunction<_IdNative, _IdDart>('rrk_bm25_close');

  final _OpenDart open;
  final _OpenBytesDart openBytes;
  final _OpenIndexCfgDart openIndexCacheConfigure;
  final _DiskLimitDart setDiskLimit;
  final _CloseDart close;
  final _QueryDart metaJson;
  final _QueryDart tocJson;
  final _QueryDart chaptersJson;
  final _QueryDart cover;
  final _ErrorDart lastError;
  final _ErrorCodeDart lastErrorCode;
  final _CacheCfgDart contentCacheConfigure;
  final _ErrorDart contentCacheStats;
  final _ProgressDart progressOf;
  final _LocateDart locate;
  final _MapOffsetsDart mapOffsets;
  final _SliceDart sliceText;
  final _HeadingsDart loadHeadings;
  final _ThumbDart imageThumbnail;
  final _SearchChapterDart searchChapter;
  final _ErrorCodeDart layoutCancel;
  final _ErrorDart stats;
  final _LoadChapterDart loadChapter;
  final _PagesDart pagesJson;
  final _PageAtDart pageAt;
  final _HitDart hitTest;
  final _PrefetchDart prefetch;

  // ABI 13：样式/视口句柄
  final _StyleCreateDart styleCreate;
  final _StyleDestroyDart styleDestroy;
  final _StyleSetFontFamilyDart styleSetFontFamily;
  final _StyleSetFontSizeDart styleSetFontSize;
  final _StyleSetLineHeightDart styleSetLineHeight;
  final _StyleSetIndentDart styleSetParaIndentEm;
  final _StyleSetAlignDart styleSetAlign;
  final _StyleSetF32Dart styleSetParaSpacingEm;
  final _StyleSetF32Dart styleSetLetterSpacing;
  final _StyleSetPaddingDart styleSetPagePadding;
  final _FontRegisterDart registerFontBytes;
  final _RectsDart rectsForRange;
  final _ViewportCreateDart viewportCreate;
  final _ViewportDestroyDart viewportDestroy;
  final _ViewportSetSizeDart viewportSetSize;
  final _ViewportSetDprDart viewportSetDpr;
  final _CacheCfgDart cacheConfigure;
  final _RenderDart renderPage;
  final _BufFreeDart bufFree;
  final _AbiDart abiVersion;
  final _BookKindDart bookKind;
  final _PageCountDart pageCount;
  final _LoadPageDart loadPage;
  final _LoadResourceDart loadResource;
  final _ImageDimDart imageDimensions;
  final _PngBgraDart encodePngBgra;
  final _SearchOpenDart searchOpen;
  final _SearchNextDart searchNext;
  final _IdDart searchCancel;
  final _HandleToIdDart bm25Open;
  final _Bm25LoadDart bm25Load;
  final _StepDart bm25Step;
  final _PullDart bm25Pull;
  final _Bm25QueryDart bm25Query;
  final _IdDart bm25Close;
}

_Bindings? _b;

_Bindings get _bindings {
  final b = _b;
  if (b == null) {
    throw StateError('RrkEngine.init(libPath) 尚未调用');
  }
  return b;
}

// ---------------------------------------------------------------------------
// 引擎
// ---------------------------------------------------------------------------

/// 排版样式句柄（ABI 13）。
///
/// 不透明句柄：宿主只管创建/改字段/释放，不解释其内部。**建议整本复用同一份**
/// —— 换字号、换字体族、改对齐都是改句柄（setter），不需要重建。
class RrkStyle {
  RrkStyle._(this._b, this.handle);

  final _Bindings _b;
  final int handle;

  /// 创建样式句柄（初始字段一次性给全；之后用 setter 改）。
  factory RrkStyle({
    String fontFamily = '',
    double fontSize = 18.0,
    double lineHeight = 1.6,
    double paraIndentEm = 2.0,
    int align = 0,
  }) {
    final b = _bindings;
    final fontPtr = fontFamily.toNativeUtf8();
    try {
      final h = b.styleCreate(fontPtr, utf8.encode(fontFamily).length, fontSize, lineHeight,
          paraIndentEm, align);
      if (h == 0) throw RrkEngine._lastError(b);
      return RrkStyle._(b, h);
    } finally {
      malloc.free(fontPtr);
    }
  }

  /// 释放句柄（幂等）。
  void dispose() {
    if (handle != 0) {
      _b.styleDestroy(handle);
    }
  }

  /// 字体族（空串 = 系统字体栈）。
  void setFontFamily(String fontFamily) {
    final fontPtr = fontFamily.toNativeUtf8();
    try {
      final code = _b.styleSetFontFamily(handle, fontPtr, utf8.encode(fontFamily).length);
      if (code != 0) throw RrkEngine._lastError(_b);
    } finally {
      malloc.free(fontPtr);
    }
  }

  /// 字号（pt）。
  void setFontSize(double fontSize) {
    final code = _b.styleSetFontSize(handle, fontSize);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 行高倍数。
  void setLineHeight(double lineHeight) {
    final code = _b.styleSetLineHeight(handle, lineHeight);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 首行缩进 em 数（0 = 不缩进）。
  void setParaIndentEm(double em) {
    final code = _b.styleSetParaIndentEm(handle, em);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 对齐（0=Start 1=Center 2=End 3=Justify）。
  void setAlign(int align) {
    final code = _b.styleSetAlign(handle, align);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 段落间距 em 数（默认 0.35em；0 = 段落紧贴）。
  void setParaSpacingEm(double em) {
    final code = _b.styleSetParaSpacingEm(handle, em);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 字间距（px，默认 0.0）。
  void setLetterSpacing(double px) {
    final code = _b.styleSetLetterSpacing(handle, px);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 页面四边内边距（逻辑像素 px）。排版视口自动扣除，导出坐标自动偏移。
  void setPagePadding({
    double left = 0.0,
    double top = 0.0,
    double right = 0.0,
    double bottom = 0.0,
  }) {
    final code = _b.styleSetPagePadding(handle, left, top, right, bottom);
    if (code != 0) throw RrkEngine._lastError(_b);
  }
}

/// 排版视口句柄（ABI 13）：CSS 像素尺寸 + dpr。
///
/// 窗口旋转 / 分屏改 [setSize]，不重建句柄。
class RrkViewport {
  RrkViewport._(this._b, this.handle);

  final _Bindings _b;
  final int handle;

  /// 创建视口句柄。
  factory RrkViewport({double width = 390.0, double height = 842.0, double dpr = 3.0}) {
    final b = _bindings;
    final h = b.viewportCreate(width, height, dpr);
    if (h == 0) throw RrkEngine._lastError(b);
    return RrkViewport._(b, h);
  }

  /// 释放句柄（幂等）。
  void dispose() {
    if (handle != 0) {
      _b.viewportDestroy(handle);
    }
  }

  /// 更新视口尺寸（CSS 像素）。
  void setSize(double width, double height) {
    final code = _b.viewportSetSize(handle, width, height);
    if (code != 0) throw RrkEngine._lastError(_b);
  }

  /// 更新 dpr。
  void setDpr(double dpr) {
    final code = _b.viewportSetDpr(handle, dpr);
    if (code != 0) throw RrkEngine._lastError(_b);
  }
}

class RrkEngine {
  /// 最近一次 [init] 使用的显式库路径（Isolate 包装器在子 isolate 中复用它）。
  static String? _libPath;

  /// 加载原生内核库并校验 ABI 版本。
  ///
  /// [libPath] 省略时按下列顺序自动解析（便于宿主零配置接入）：
  /// 1. 显式参数 [libPath]；
  /// 2. 环境变量 `RRK_LIB`；
  /// 3. 平台默认名：Android `librrk_ffi.so`（jniLibs/APK 提供，系统链接器定位）、
  ///    Windows `rrk_ffi.dll`、macOS `librrk_ffi.dylib`、其它 `librrk_ffi.so`；
  /// 4. iOS：静态链接进宿主，走 `DynamicLibrary.process()`。
  static void init([String? libPath]) {
    final DynamicLibrary lib;
    final explicit = libPath ?? Platform.environment['RRK_LIB'];
    if (explicit != null && explicit.isNotEmpty) {
      lib = DynamicLibrary.open(explicit);
    } else if (Platform.isIOS) {
      lib = DynamicLibrary.process();
    } else {
      lib = DynamicLibrary.open(_defaultLibName());
    }
    // 先单独查版本再解析全部符号：加载旧版原生库时给出明确的 ABI 不匹配
    // 错误，而不是在 _Bindings 构造里因「新符号不存在」抛 ArgumentError。
    final abiFn = lib.lookupFunction<_AbiNative, _AbiDart>('rrk_abi_version');
    final abi = abiFn();
    if (abi != kRrkAbiVersion) {
      throw RrkException(1999, 'ABI 版本不匹配：内核=$abi，封装=$kRrkAbiVersion');
    }
    _libPath = explicit;
    _b = _Bindings(lib);
  }

  /// 向内核排版器池注册自定义字体字节（TTF/OTF/TTC，ABI 14）。
  ///
  /// 与 Flutter 侧加载同一份字体字节后，Parley 断行与 Flutter 绘制使用同一
  /// 字宽，解决跨引擎字体回退/字重差异导致的行宽错位。可多次调用注册多份字体。
  static void registerFontBytes(Uint8List bytes) {
    if (bytes.isEmpty) throw RrkException(1004, '字体字节为空');
    final b = _bindings;
    final src = malloc<Uint8>(bytes.length);
    try {
      src.asTypedList(bytes.length).setAll(0, bytes);
      final code = b.registerFontBytes(src, bytes.length);
      if (code != 0) throw _lastError(b);
    } finally {
      malloc.free(src);
    }
  }

  /// 未显式指定库路径时的平台默认库名。
  static String _defaultLibName() {
    if (Platform.isAndroid) return 'librrk_ffi.so';
    if (Platform.isMacOS) return 'librrk_ffi.dylib';
    if (Platform.isWindows) return 'rrk_ffi.dll';
    return 'librrk_ffi.so';
  }

  /// 汇总观测统计（原始 JSON）：open_books / searches / indexes /
  /// layout{hits,misses} / content{toc,chapter,outline}。埋点用。
  static String statsJson() {
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.stats(outPtr, outLen);
      if (code != 0) throw _lastError(b);
      return _takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 请求取消进行中的排版（尽力取消，块粒度）：正在跑的 `pagesOf` 以 1005
  /// 返回；没有进行中布局时调用无副作用。可从任意线程调用。
  static void cancelLayout() {
    _bindings.layoutCancel();
  }

  /// 配置三要素缓存（目录 + 内存上限 MB）。
  static void configureCache(String dir, {int memBytes = 64 * 1024 * 1024}) {
    final b = _bindings;
    final p = dir.toNativeUtf8();
    try {
      final code = b.cacheConfigure(p, utf8.encode(dir).length, memBytes);
      if (code != 0) throw _lastError(b);
    } finally {
      malloc.free(p);
    }
  }

  /// 配置内容级缓存（目录树/章文本/章大纲；key 只含内容 hash，命中免重新解析）。
  /// 空路径 = 关闭。issue #12。
  static void configureContentCache(String dir,
      {int memBytes = 32 * 1024 * 1024}) {
    final b = _bindings;
    final p = dir.toNativeUtf8();
    try {
      final code =
          b.contentCacheConfigure(p, utf8.encode(dir).length, memBytes);
      if (code != 0) throw _lastError(b);
    } finally {
      malloc.free(p);
    }
  }

  /// 独立配置 **open 索引缓存**（ABI 12）。
  ///
  /// 不调用时 open 索引缓存跟随内容级缓存目录（旧行为）；调用后开关独立：
  /// 可只开 open 索引而不缓存章文本，或关掉内容级缓存仍保留 open 索引。
  /// 空路径 = 显式关闭 open 索引持久化。
  static void configureOpenIndexCache(String dir) {
    final b = _bindings;
    final p = dir.toNativeUtf8();
    try {
      final code = b.openIndexCacheConfigure(p, utf8.encode(dir).length);
      if (code != 0) throw _lastError(b);
    } finally {
      malloc.free(p);
    }
  }

  /// 设置磁盘缓存配额（ABI 12，字节；0 = 关闭裁剪）。
  ///
  /// 进程级生效，布局 / 内容级 / open 索引三类缓存目录各自按 mtime 裁剪到
  /// 该上限。惰性生效：已存在的超限目录在下一次写入时才裁剪。
  static void setCacheDiskLimit(int bytes) {
    final b = _bindings;
    final code = b.setDiskLimit(bytes < 0 ? 0 : bytes);
    if (code != 0) throw _lastError(b);
  }

  /// 内容级缓存命中统计（原始 JSON：toc/chapter/outline/open 各 hits/misses）。
  /// issue #12 + open 索引持久化（ROADMAP 章级/页级缓存持久化）。
  static String contentCacheStatsJson() {
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.contentCacheStats(outPtr, outLen);
      if (code != 0) throw _lastError(b);
      return _takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 打开一本书（文件路径）。
  static RrkBook openBook(String path) {
    final b = _bindings;
    final pathPtr = path.toNativeUtf8();
    try {
      final handle = b.open(pathPtr, utf8.encode(path).length);
      if (handle == 0) {
        throw _lastError(b);
      }
      return RrkBook._(handle);
    } finally {
      malloc.free(pathPtr);
    }
  }

  /// [openBook] 的异步/Isolate 版本：格式嗅探 + 目录解析 + 索引重建在子
  /// isolate 执行，大书开书不卡 UI。返回的句柄为进程级整数，主 isolate 可
  /// 继续使用。
  static Future<RrkBook> openBookAsync(String path) async {
    _bindings; // 主 isolate 必须已 init（与 openBook 的前置条件一致）
    final libPath = _libPath;
    final handle = await Isolate.run(() {
      RrkEngine.init(libPath);
      final b = _bindings;
      final pathPtr = path.toNativeUtf8();
      try {
        final h = b.open(pathPtr, utf8.encode(path).length);
        if (h == 0) throw _lastError(b);
        return h;
      } finally {
        malloc.free(pathPtr);
      }
    });
    return RrkBook._(handle);
  }

  /// 打开一本**内存中的书**（ABI 12）。
  ///
  /// 用于 Android `content://`/SAF、iOS security-scoped URL、网盘流、
  /// 解密后字节等没有可用文件路径的场景。数据会被拷贝进内核自有缓冲，
  /// 本方法返回后 [data] 即可释放。[name] 仅用于格式嗅探，建议带扩展名
  /// （如 `book.epub`）；省略时靠内容嗅探。
  static RrkBook openBookBytes(Uint8List data, {String? name}) {
    if (data.isEmpty) {
      throw RrkException(1004, '书数据为空');
    }
    final b = _bindings;
    final buf = malloc<Uint8>(data.length);
    final Pointer<Utf8> namePtr = name == null ? nullptr : name.toNativeUtf8();
    try {
      buf.asTypedList(data.length).setAll(0, data);
      final handle = b.openBytes(
        buf,
        data.length,
        namePtr,
        name == null ? 0 : utf8.encode(name).length,
      );
      if (handle == 0) {
        throw _lastError(b);
      }
      return RrkBook._(handle);
    } finally {
      malloc.free(buf);
      if (name != null) malloc.free(namePtr);
    }
  }

  static RrkException _lastError(_Bindings b) {
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      b.lastError(outPtr, outLen);
      final msg = _takeBuffer(b, outPtr.value, outLen.value);
      // 稳定错误码（issue #11）：与消息同源；老库无此符号时退回 1001
      var code = 1001;
      try {
        code = b.lastErrorCode();
      } catch (_) {}
      if (code == 0) code = 1001;
      return RrkException(code, msg ?? '未知错误');
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 取走内核缓冲 → Dart 字符串，并释放缓冲。
  static String? _takeBuffer(_Bindings b, Pointer<Uint8> ptr, int len) {
    if (ptr == nullptr || len == 0) return null;
    final bytes = Uint8List.fromList(ptr.asTypedList(len));
    b.bufFree(ptr, len);
    return utf8.decode(bytes);
  }

  /// 取走内核缓冲 → Dart 字节，并释放缓冲。
  static Uint8List? _takeBytes(_Bindings b, Pointer<Uint8> ptr, int len) {
    if (ptr == nullptr || len == 0) return null;
    final bytes = Uint8List.fromList(ptr.asTypedList(len));
    b.bufFree(ptr, len);
    return bytes;
  }
}

// ---------------------------------------------------------------------------
// 图像工具（与书句柄无关的纯字节能力）
// ---------------------------------------------------------------------------

/// 图片头部尺寸（只读文件头，未解码像素）。
class RrkImageSize {
  RrkImageSize._(this.width, this.height, this.format, this.mime);
  final int width;
  final int height;

  /// `png` / `jpeg` / `gif` / `bmp` / `webp`。
  final String format;

  /// 如 `image/png`。
  final String mime;

  @override
  String toString() => 'RrkImageSize(${width}x$height $format)';
}

/// 图像工具：尺寸头解析 + BGRA→PNG 编码。
///
/// 两者都不落盘（落盘归宿主）、都不解码/不做色彩管理，只做字节级工作。
class RrkImage {
  /// 解码整图并等比缩到 [maxEdge]（长边）以内 → `(rgba, width, height)`（RGBA8）。
  ///
  /// 原图已在限内则不缩仅解码；AVIF/HEIC 等内核不解像素的格式抛
  /// 1002（宿主取原始字节自行解码），无法识别同样 1002、损坏 1003。
  /// 书架/封面缩略图一条龙；页缩略图请用 `renderPage(targetWidth)`。
  static (Uint8List, int, int) thumbnail(Uint8List bytes, {int maxEdge = 320}) {
    if (bytes.isEmpty) throw RrkException(1004, '图片缓冲为空');
    final b = _bindings;
    final src = malloc<Uint8>(bytes.length);
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    final w = malloc<Uint32>();
    final h = malloc<Uint32>();
    try {
      src.asTypedList(bytes.length).setAll(0, bytes);
      final code =
          b.imageThumbnail(src, bytes.length, maxEdge, outPtr, outLen, w, h);
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
      final rgba =
          RrkEngine._takeBytes(b, outPtr.value, outLen.value) ?? Uint8List(0);
      return (rgba, w.value, h.value);
    } finally {
      malloc.free(src);
      malloc.free(outPtr);
      malloc.free(outLen);
      malloc.free(w);
      malloc.free(h);
    }
  }

  /// 只读图片头取尺寸；无法识别的格式/畸形字节返回 null。
  ///
  /// 只扫头部（PNG IHDR / JPEG SOFn / GIF / BMP / WebP chunk），不分配像素缓冲。
  /// 便捷版：内部把 [bytes] 拷贝一次到原生内存，需零拷贝请用 [dimensionsPtr]。
  static RrkImageSize? dimensions(Uint8List bytes) {
    if (bytes.isEmpty) return null;
    final src = malloc<Uint8>(bytes.length);
    try {
      src.asTypedList(bytes.length).setAll(0, bytes);
      return dimensionsPtr(src, bytes.length);
    } finally {
      malloc.free(src);
    }
  }

  /// 同上，直接读调用方持有的原生缓冲（**零拷贝**）。
  static RrkImageSize? dimensionsPtr(Pointer<Uint8> data, int len) {
    if (data == nullptr || len == 0) return null;
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.imageDimensions(data, len, outPtr, outLen);
      if (code == 2) return null; // 无法识别（软结果，非错误）
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value);
      if (json == null) return null;
      final m = jsonDecode(json) as Map<String, dynamic>;
      return RrkImageSize._(m['width'] as int, m['height'] as int,
          m['format'] as String, m['mime'] as String);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// BGRA 原始位图 → PNG 字节（8 位 RGBA 标准 PNG）。
  ///
  /// [stride] 为源缓冲每行字节数（0 = 紧凑 `width*4`）。
  /// 便捷版：内部拷贝一次（页位图可达数 MB，宿主已有原生缓冲请用 [encodePngFromBgraPtr]）。
  static Uint8List encodePngFromBgra(Uint8List bgra,
      {required int width, required int height, int stride = 0}) {
    if (bgra.isEmpty) {
      throw RrkException(1004, '位图缓冲为空');
    }
    final src = malloc<Uint8>(bgra.length);
    try {
      src.asTypedList(bgra.length).setAll(0, bgra);
      return encodePngFromBgraPtr(src, bgra.length,
          width: width, height: height, stride: stride);
    } finally {
      malloc.free(src);
    }
  }

  /// 同上，直接读调用方持有的原生缓冲（**零拷贝入参**，内核只读不接管所有权）。
  static Uint8List encodePngFromBgraPtr(Pointer<Uint8> src, int srcLen,
      {required int width, required int height, int stride = 0}) {
    if (src == nullptr || srcLen == 0) {
      throw RrkException(1004, '位图缓冲为空');
    }
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code =
          b.encodePngBgra(width, height, stride, src, srcLen, outPtr, outLen);
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
      return RrkEngine._takeBytes(b, outPtr.value, outLen.value) ?? Uint8List(0);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }
}

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

class BookMeta {
  BookMeta._(this.title, this.authors, this.language, this.description,
      this.format, this.contentHash);
  final String title;
  final List<String> authors;
  final String? language;

  /// 简介（EPUB `dc:description` / MOBI EXTH 103·104）；缺失为 null。
  final String? description;
  final String format;
  final String contentHash;

  static BookMeta _fromJson(Map<String, dynamic> j) => BookMeta._(
      j['title'] as String,
      (j['authors'] as List).cast<String>(),
      j['language'] as String?,
      j['description'] as String?,
      j['format'] as String,
      j['contentHash'] as String);

  @override
  String toString() => 'BookMeta($title / ${authors.join(",")} / $format)';
}

class TocNode {
  TocNode._(this.title, this.chapter, this.anchor, this.children);
  final String title;
  final int chapter;

  /// 章内字节偏移锚点（目标元素起点）；无 fragment/无法解析时为 null。
  final int? anchor;
  final List<TocNode> children;

  static List<TocNode> _listFromJson(List<dynamic> js) => js
      .map((e) => TocNode._(e['title'] as String, e['chapter'] as int,
          e['anchor'] as int?, _listFromJson((e['children'] as List?) ?? const [])))
      .toList();
}

class ChapterEntry {
  ChapterEntry._(this.id, this.title, this.href, this.charLen, this.byteStart, this.byteEnd, this.part);
  final int id;
  final String? title;

  /// 稳定定位串（进度/同步的章节身份键）：EPUB = 包内路径、TXT = `txt:<字符偏移>`、
  /// MOBI = `mobi:<序号>`、CBZ = 页名、PDF = `pdf:<序号>`。
  final String href;
  final int charLen;
  final int byteStart;
  final int byteEnd;
  final int part;

  static List<ChapterEntry> _listFromJson(List<dynamic> js) => js
      .map((e) => ChapterEntry._(e['id'] as int, e['title'] as String?,
          e['href'] as String? ?? '', e['charLen'] as int,
          e['byteStart'] as int, e['byteEnd'] as int, e['part'] as int))
      .toList();

  @override
  String toString() => 'ChapterEntry(#$id ${title ?? "（无标题）"} $href ≈$charLen 字)';
}

class ChapterBlock {
  ChapterBlock._(this.type, this.text, this.level, this.indent, this.key, this.alt, this.rows);
  final String type; // h / p / img / table

  /// 块文本（v9：由部件流按序重建——文本切自章文本字节、图片插
  /// `\u{FFFC}key\u{FFFC}` 标记，与旧格式内嵌 text 逐字节一致）。
  /// 表格为格文本拼接（格间 `\t`、行间 `\n`）。
  final String? text;
  final int? level;
  final bool? indent;
  final String? key;
  final String? alt;

  /// 表格行列（仅 `type == "table"`）：`rows[r][c]` = 第 r 行第 c 格文本，
  /// 格内图片同样以 `\u{FFFC}key\u{FFFC}` 标记。宿主按此渲染真表格。
  final List<List<String>>? rows;

  /// [js] 为 blocks JSON 数组；[text] 为同源正文的 UTF-8 字节（部件按区间切）。
  static List<ChapterBlock> _listFromJson(List<dynamic> js, Uint8List text) => js.map((e) {
        final parts = e['parts'] as List?;
        String? t;
        if (parts != null) {
          t = _rebuildParts(parts, text);
        }
        List<List<String>>? rows;
        if (e['type'] == 'table') {
          rows = ((e['rows'] as List?) ?? const [])
              .map((row) => ((row as List)).map((cell) => _rebuildParts(cell as List, text)).toList())
              .toList();
          // 表格 text = 格文本拼接（与内核 PlainBlock::Table 口径一致）
          t = rows.map((r) => r.join('\t')).join('\n');
        }
        return ChapterBlock._(
            e['type'] as String,
            t,
            e['level'] as int?,
            e['indent'] as bool?,
            e['key'] as String?,
            e['alt'] as String?,
            rows);
      }).toList();

  /// 部件数组 → 文本（文本切章文字节、图片插标记；与内核重建口径逐字节一致）。
  static String _rebuildParts(List parts, Uint8List text) {
    final sb = StringBuffer();
    for (final p in parts) {
      if (p is List && p.length == 2) {
        final s = p[0] as int;
        final en = p[1] as int;
        if (en > s && s >= 0 && en <= text.length) {
          sb.write(utf8.decode(text.sublist(s, en)));
        }
      } else if (p is List && p.length == 1 && p[0] is String) {
        sb.write('\u{FFFC}${p[0]}\u{FFFC}');
      }
    }
    return sb.toString();
  }

  @override
  String toString() => 'ChapterBlock($type ${text ?? key ?? ""})';
}

/// 版式行（行表条目）。
class ReaderLine {
  ReaderLine._(this.start, this.end, this.height, this.paraStart);
  final int start;
  final int end;
  final double height;
  final bool paraStart;
}

/// 文本 run（字体/字号/位置；文本范围 = 章文本 UTF-8 字节偏移）。
class ReaderRun {
  ReaderRun._(this.line, this.x, this.baseline, this.fontSize, this.bold, this.italic,
      this.underline, this.strikethrough, this.superscript, this.subscript, this.start, this.end);
  final int line;
  final double x;
  final double baseline;
  final double fontSize;
  final bool bold;
  final bool italic;
  final bool underline;
  final bool strikethrough;

  /// 上/下标：内核已按 0.75 字号 + 基线偏移排版，宿主只需按 [fontSize] 绘制。
  final bool superscript;
  final bool subscript;
  final int start;
  final int end;
}

/// 页内插图（EPUB/MOBI 块级图；配合 [RrkBook.loadResource] 取字节）。
class ReaderImage {
  ReaderImage._(this.key, this.x, this.y, this.width, this.height);
  final String key;
  final double x;
  final double y;
  final double width;
  final double height;
}

/// 版式页（几何模式数据面 → Flutter 自绘）。
class ReaderPage {
  ReaderPage._(
      this.index, this.start, this.end, this.height, this.lines, this.runs, this.images);
  final int index;
  final int start;
  final int end;
  final double height;
  final List<ReaderLine> lines;
  final List<ReaderRun> runs;
  final List<ReaderImage> images;

  static ReaderPage _fromJson(Map<String, dynamic> j) => ReaderPage._(
      j['index'] as int,
      j['start'] as int,
      j['end'] as int,
      (j['height'] as num).toDouble(),
      (j['lines'] as List)
          .map((e) => ReaderLine._(e['s'] as int, e['e'] as int, (e['h'] as num).toDouble(),
              e['p'] as bool))
          .toList(),
      (j['runs'] as List)
          .map((e) => ReaderRun._(
              e['l'] as int,
              (e['x'] as num).toDouble(),
              (e['y'] as num).toDouble(),
              (e['fs'] as num).toDouble(),
              e['b'] as bool,
              e['i'] as bool,
              (e['u'] as bool?) ?? false,
              (e['st'] as bool?) ?? false,
              (e['sup'] as bool?) ?? false,
              (e['sub'] as bool?) ?? false,
              e['s'] as int,
              e['e'] as int))
          .toList(),
      ((j['images'] as List?) ?? const [])
          .map((e) => ReaderImage._(e['key'] as String, (e['x'] as num).toDouble(),
              (e['y'] as num).toDouble(), (e['w'] as num).toDouble(),
              (e['h'] as num).toDouble()))
          .toList());
}

/// 页内命中结果（ABI 14）：坐标 + 命中内链/插图（无则为 null）。
class RrkHitInfo {
  RrkHitInfo._(this.offset, this.line, this.rangeStart, this.rangeEnd, this.link, this.image);
  final int offset;
  final int line;
  final int rangeStart;
  final int rangeEnd;

  /// 命中内链目标 href（EPUB 包内路径或 `#frag`）。
  final String? link;

  /// 命中页内插图的资源 key。
  final String? image;
}

/// 页内矩形（选区/搜索高亮/划线笔记反查结果）。
class RrkRect {
  RrkRect._(this.x, this.y, this.width, this.height, this.line);
  final double x;
  final double y;
  final double width;
  final double height;
  final int line;
}

/// 正文内链区间：清洗后章文本字节区间 → 目标 href（EPUB 为包内路径或 `#frag`）。
class ChapterLink {
  ChapterLink._(this.start, this.end, this.href);
  final int start;
  final int end;
  final String href;
}

class ChapterContent {
  ChapterContent._(this.id, this.text, this.blocks, this.links);
  final int id;
  final String text;
  final List<ChapterBlock> blocks;

  /// 正文内链区间（无链接的书为空）。
  final List<ChapterLink> links;
}

/// 页级格式（CBZ / PDF）的一页。
class PagedPage {
  PagedPage._(this.kind, this.text, this.blocks, this.imageKey, this.mime);

  /// `image`（页图）或 `text`（L1 抽取文本）。
  final String kind;
  final String? text;
  final List<ChapterBlock> blocks;

  /// 图片页的资源 key（配合 `loadResource` 取字节）。
  final String? imageKey;
  final String? mime;

  static PagedPage _fromJson(Map<String, dynamic> j) {
    final text = j['text'] as String?;
    return PagedPage._(
      j['kind'] as String,
      text,
      ChapterBlock._listFromJson(
          (j['blocks'] as List?) ?? const [], utf8.encode(text ?? '')),
      j['key'] as String?,
      j['mime'] as String?,
    );
  }
}

/// 检索命中：定位信息（章 + 章内偏移）与上下文片段。
class SearchHit {
  SearchHit._(this.chapter, this.offset, this.len, this.snippet, this.snippetOffset);

  /// 所在章。
  final int chapter;

  /// 章正文（`loadChapter().text`）中的 **UTF-8 字节偏移**，与目录锚点/内链同坐标系。
  final int offset;

  /// 命中长度（字节）。
  final int len;

  /// 上下文片段（超长时两端带 `…`）。
  final String snippet;

  /// 片段在所属段落文本中的起点（字节），供局部高亮。
  final int snippetOffset;

  @override
  String toString() => 'SearchHit(#$chapter @$offset "$snippet")';
}

/// 一批检索结果（拉模式分块）。
class SearchBatch {
  SearchBatch._(this.hits, this.scanned, this.total, this.done);

  final List<SearchHit> hits;

  /// 已扫完的章数（含跳过的图片章）。
  final int scanned;

  /// 全书章数。
  final int total;

  /// 是否已扫完全书（此批之后没有更多命中）。
  final bool done;

  /// 进度 0..1。
  double get progress => total == 0 ? 1.0 : (scanned / total).clamp(0.0, 1.0);

  @override
  String toString() => 'SearchBatch(${hits.length} 条, $scanned/$total, done=$done)';
}

/// BM25 索引构建进度。
class Bm25Progress {
  Bm25Progress._(this.built, this.total, this.done, this.terms, this.bytes);

  /// 已投喂章数。
  final int built;

  /// 全书章数。
  final int total;

  /// 是否建完（建完后才能 `pull` / `query`）。
  final bool done;

  /// 唯一词项数。
  final int terms;

  /// 序列化索引字节数（未建完为 0）。
  final int bytes;

  double get ratio => total == 0 ? 1.0 : (built / total).clamp(0.0, 1.0);

  @override
  String toString() => 'Bm25Progress($built/$total, done=$done, $terms 词项, $bytes 字节)';
}

/// BM25 排序命中（章级）。
class Bm25Hit {
  Bm25Hit._(this.chapter, this.score);
  final int chapter;
  final double score;

  @override
  String toString() => 'Bm25Hit(#$chapter ${score.toStringAsFixed(4)})';
}

// ---------------------------------------------------------------------------
// 书
// ---------------------------------------------------------------------------

class RrkBook {
  RrkBook._(this._handle) {
    _finalizer.attach(this, _handle, detach: this);
  }

  static final Finalizer<int> _finalizer = Finalizer((handle) {
    final b = _b;
    if (b != null && handle != 0) {
      b.close(handle); // 兜底：GC 时未 close 的句柄交还内核
    }
  });

  int _handle;
  bool _closed = false;

  int get handle => _handle;

  void _check() {
    if (_closed || _handle == 0) {
      throw RrkException(1004, '书已关闭');
    }
  }

  Never _throwCode(int code) {
    final e = RrkEngine._lastError(_bindings);
    throw RrkException(code, e.message);
  }

  /// 书目元数据。
  BookMeta meta() {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.metaJson(_handle, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value);
      return BookMeta._fromJson(jsonDecode(json!) as Map<String, dynamic>);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 目录树。
  List<TocNode> toc() {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.tocJson(_handle, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value);
      return TocNode._listFromJson(jsonDecode(json!) as List<dynamic>);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 章索引。
  List<ChapterEntry> chapters() {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.chaptersJson(_handle, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value);
      return ChapterEntry._listFromJson(jsonDecode(json!) as List<dynamic>);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 书类型：0=Text 1=ImageGallery 2=Paged（-1 = 非法句柄）。
  int get kind => _bindings.bookKind(_handle);

  /// 页数（仅 CBZ/PDF；重排格式抛错）。
  int pageCount() {
    _check();
    final out = malloc<Uint32>();
    try {
      final code = _bindings.pageCount(_handle, out);
      if (code != 0) _throwCode(code);
      return out.value;
    } finally {
      malloc.free(out);
    }
  }

  /// 读一页（CBZ 图片页 / PDF 文本页）。
  PagedPage loadPage(int index) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.loadPage(_handle, index, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
      return PagedPage._fromJson(jsonDecode(json) as Map<String, dynamic>);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 按 key 取资源原始字节（图片页等）。
  Uint8List loadResource(String key) {
    _check();
    final b = _bindings;
    final keyPtr = key.toNativeUtf8();
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code =
          b.loadResource(_handle, keyPtr, utf8.encode(key).length, outPtr, outLen);
      if (code != 0) _throwCode(code);
      return RrkEngine._takeBytes(b, outPtr.value, outLen.value) ?? Uint8List(0);
    } finally {
      malloc.free(keyPtr);
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  static (Uint8List, String, String) _loadChapterRaw(int handle, int chapterId) {
    final b = _bindings;
    final textPtr = malloc<Pointer<Uint8>>();
    final textLen = malloc<IntPtr>();
    final blocksPtr = malloc<Pointer<Uint8>>();
    final blocksLen = malloc<IntPtr>();
    final linksPtr = malloc<Pointer<Uint8>>();
    final linksLen = malloc<IntPtr>();
    try {
      final code = b.loadChapter(
          handle, chapterId, textPtr, textLen, blocksPtr, blocksLen, linksPtr, linksLen);
      if (code != 0) throw RrkException(code, RrkEngine._lastError(b).message);
      // 正文保留原始 UTF-8 字节：blocks 部件流按字节区间切片（v9）
      final textBytes =
          RrkEngine._takeBytes(b, textPtr.value, textLen.value) ?? Uint8List(0);
      final blocksJson = RrkEngine._takeBuffer(b, blocksPtr.value, blocksLen.value) ?? '[]';
      final linksJson = RrkEngine._takeBuffer(b, linksPtr.value, linksLen.value) ?? '[]';
      return (textBytes, blocksJson, linksJson);
    } finally {
      malloc.free(textPtr);
      malloc.free(textLen);
      malloc.free(blocksPtr);
      malloc.free(blocksLen);
      malloc.free(linksPtr);
      malloc.free(linksLen);
    }
  }

  static ChapterContent _parseChapter(int chapterId, (Uint8List, String, String) raw) {
    final (textBytes, blocksJson, linksJson) = raw;
    return ChapterContent._(
        chapterId,
        utf8.decode(textBytes),
        ChapterBlock._listFromJson(jsonDecode(blocksJson) as List<dynamic>, textBytes),
        (jsonDecode(linksJson) as List<dynamic>)
            .map((e) => ChapterLink._(
                e['start'] as int, e['end'] as int, e['href'] as String))
            .toList());
  }

  /// 加载一章（正文 + 块结构）。
  ChapterContent loadChapter(int chapterId) {
    _check();
    return _parseChapter(chapterId, _loadChapterRaw(_handle, chapterId));
  }

  /// [loadChapter] 的异步/Isolate 版本（解压 + 清洗在子 isolate，不阻塞 UI）。
  Future<ChapterContent> loadChapterAsync(int chapterId) async {
    _check();
    final handle = _handle;
    final libPath = RrkEngine._libPath;
    final raw = await Isolate.run(() {
      RrkEngine.init(libPath);
      return _loadChapterRaw(handle, chapterId);
    });
    return _parseChapter(chapterId, raw);
  }

  static String _pagesJsonRaw(int handle, int chapterId, int style, int viewport) {
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.pagesJson(handle, chapterId, style, viewport, outPtr, outLen);
      if (code != 0) throw RrkException(code, RrkEngine._lastError(b).message);
      return RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '[]';
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  static List<ReaderPage> _parsePages(String json) => (jsonDecode(json) as List<dynamic>)
      .map((e) => ReaderPage._fromJson(e as Map<String, dynamic>))
      .toList();

  /// 排版一章 → 页数组（几何模式）。
  ///
  /// ABI 13：排版参数走 [RrkStyle] / [RrkViewport] 句柄。宿主应复用同一份
  /// 句柄（换字号 = 改句柄，不是重建），避免每次调用重建。
  List<ReaderPage> pagesOf(int chapterId, RrkStyle style, RrkViewport viewport) {
    _check();
    return _parsePages(_pagesJsonRaw(_handle, chapterId, style.handle, viewport.handle));
  }

  /// [pagesOf] 的异步/Isolate 版本：整章排版（解压 + 清洗 + 断行 + 分页）
  /// 在子 isolate 执行，不阻塞 UI 线程。句柄为进程级整数，可跨 isolate 使用；
  /// 子 isolate 会用同一库路径重新初始化 FFI 绑定。
  Future<List<ReaderPage>> pagesOfAsync(
      int chapterId, RrkStyle style, RrkViewport viewport) async {
    _check();
    final handle = _handle;
    final styleHandle = style.handle;
    final viewportHandle = viewport.handle;
    final libPath = RrkEngine._libPath;
    final json = await Isolate.run(() {
      RrkEngine.init(libPath);
      return _pagesJsonRaw(handle, chapterId, styleHandle, viewportHandle);
    });
    return _parsePages(json);
  }

  /// 语义偏移 → 页下标（进度恢复；缓存命中免排版）。
  int pageAt(int chapterId, int charOffset, RrkStyle style, RrkViewport viewport) {
    _check();
    final b = _bindings;
    final out = malloc<Uint32>();
    try {
      final code = b.pageAt(_handle, chapterId, charOffset, style.handle, viewport.handle, out);
      if (code != 0) _throwCode(code);
      return out.value;
    } finally {
      malloc.free(out);
    }
  }

  /// 语义坐标 → 全书进度 [0,1]（估算口径：按章权重，进度条/跨设备同步用）。
  double progressOf(int chapterId, int byteOffset) {
    _check();
    final out = malloc<Float>();
    try {
      final code = _bindings.progressOf(_handle, chapterId, byteOffset, out);
      if (code != 0) _throwCode(code);
      return out.value;
    } finally {
      malloc.free(out);
    }
  }

  /// 进度 [0,1] → (chapterId, 章内字节偏移)；建议再经 pageAt 精确定页。
  (int, int) locateByPercent(double percent) {
    _check();
    final c = malloc<Uint32>();
    final o = malloc<Uint32>();
    try {
      final code = _bindings.locate(_handle, percent, c, o);
      if (code != 0) _throwCode(code);
      return (c.value, o.value);
    } finally {
      malloc.free(c);
      malloc.free(o);
    }
  }

  /// 批量偏移映射：章文本 UTF-8 字节偏移 ↔ UTF-16 code unit 偏移
  /// （Dart 字符串即 UTF-16，标注/选区必经）。非边界自动夹取（详见内核文档）。
  List<int> mapOffsets(int chapterId, List<int> offsets,
      {bool toUtf16 = true}) {
    _check();
    if (offsets.isEmpty) return const [];
    final b = _bindings;
    final inPtr = malloc<Uint32>(offsets.length);
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      for (var i = 0; i < offsets.length; i++) {
        inPtr[i] = offsets[i];
      }
      final code = b.mapOffsets(_handle, chapterId, toUtf16 ? 0 : 1, inPtr,
          offsets.length, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final bytes = RrkEngine._takeBytes(b, outPtr.value, outLen.value) ??
          Uint8List(0);
      final bd = ByteData.sublistView(bytes);
      return [
        for (var i = 0; i + 4 <= bytes.length; i += 4)
          bd.getUint32(i, Endian.little)
      ];
    } finally {
      malloc.free(inPtr);
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 选区取文：`[start, end)` 夹到字符边界后返回章文本切片（免整章拉回）。
  String sliceText(int chapterId, int start, int end) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.sliceText(_handle, chapterId, start, end, outPtr, outLen);
      if (code != 0) _throwCode(code);
      return RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '';
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 章标题块（issue #13）：`(level, 文本)` 列表，走章内容级缓存
  /// （命中免解析）；无标题/图片章返回空表。无 TOC 书的章名回填用它。
  List<(int, String)> loadHeadings(int chapterId) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.loadHeadings(_handle, chapterId, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '[]';
      return ((jsonDecode(json) as List)
          .map((e) => (e['level'] as int, e['text'] as String))
          .toList());
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 页内命中测试（页内 x,y → 语义偏移，run 级粒度）。
  (int offset, int line) hitTest(int chapterId, int pageIndex, double x, double y,
      RrkStyle style,
      RrkViewport viewport) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.hitTest(_handle, chapterId, pageIndex, x, y, style.handle, viewport.handle, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
      final m = jsonDecode(json) as Map<String, dynamic>;
      return (m['offset'] as int, m['line'] as int);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 页内命中测试（ABI 14 完整版）：除偏移/行外，还返回命中内链与页内插图。
  ///
  /// 先查插图，再按行/run 内 cluster 表定位到合法 UTF-8 字节偏移；落点若在
  /// 正文内链区间内回填 `link`，点在插图矩形内回填 `image`（资源 key）。
  RrkHitInfo hitTestInfo(int chapterId, int pageIndex, double x, double y,
      RrkStyle style, RrkViewport viewport) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.hitTest(
          _handle, chapterId, pageIndex, x, y, style.handle, viewport.handle, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
      final m = jsonDecode(json) as Map<String, dynamic>;
      final range = (m['range'] as List?) ?? const [0, 0];
      return RrkHitInfo._(
          m['offset'] as int,
          m['line'] as int,
          range[0] as int,
          range[1] as int,
          m['link'] as String?,
          m['image'] as String?);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 选区/搜索高亮/划线笔记矩形反查（ABI 14）：给定章内 UTF-8 字节区间
  /// `[startByte, endByte)`，返回它在目标页上的包围矩形列表。跨页选区逐页调用。
  List<RrkRect> rectsForRange(int chapterId, int pageIndex, int startByte, int endByte,
      RrkStyle style, RrkViewport viewport) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.rectsForRange(_handle, chapterId, pageIndex, startByte, endByte,
          style.handle, viewport.handle, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '[]';
      return (jsonDecode(json) as List<dynamic>)
          .map((e) => RrkRect._(
              (e['x'] as num).toDouble(),
              (e['y'] as num).toDouble(),
              (e['w'] as num).toDouble(),
              (e['h'] as num).toDouble(),
              e['line'] as int))
          .toList();
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 远跳预取：预热本章 + 相邻章（走缓存链路）。
  void prefetch(int chapterId, RrkStyle style, RrkViewport viewport) {
    _check();
    final b = _bindings;
    final code = b.prefetch(_handle, chapterId, style.handle, viewport.handle);
    if (code != 0) _throwCode(code);
  }

  /// 整页栅格化（PDF 原版页）→ RGBA + 尺寸。
  (Uint8List, int, int) renderPage(int pageIndex, {int targetWidth = 900}) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    final outW = malloc<Uint32>();
    final outH = malloc<Uint32>();
    try {
      final code = b.renderPage(_handle, pageIndex, targetWidth, outPtr, outLen, outW, outH);
      if (code != 0) _throwCode(code);
      final bytes = RrkEngine._takeBytes(b, outPtr.value, outLen.value) ?? Uint8List(0);
      return (bytes, outW.value, outH.value);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
      malloc.free(outW);
      malloc.free(outH);
    }
  }

  /// 封面图字节（无封面返回 null）。
  Uint8List? cover() {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.cover(_handle, outPtr, outLen);
      if (code != 0 && code != 2) _throwCode(code);
      return RrkEngine._takeBytes(b, outPtr.value, outLen.value);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 建立全书检索会话（拉模式分块、可取消）。
  ///
  /// 检索基于「宿主读到的段落文本」同源数据，命中偏移是章正文 UTF-8 字节偏移。
  RrkSearchSession search(String query,
      {bool caseSensitive = false, int contextChars = 30}) {
    _check();
    final b = _bindings;
    final q = query.toNativeUtf8();
    try {
      final id = b.searchOpen(
          _handle, q, utf8.encode(query).length, caseSensitive ? 1 : 0, contextChars);
      if (id == 0) throw RrkException(1001, RrkEngine._lastError(b).message);
      return RrkSearchSession._(id);
    } finally {
      malloc.free(q);
    }
  }

  /// 轻量**单章**搜索：不建会话，同步扫完返回整页命中（坐标与全书搜索同源）。
  /// [maxHits] = 0 取内核默认上限（1000）；命中被截断时 `SearchBatch.done`
  /// 为 false（结果不完整，可增大 maxHits 重调），真正扫完为 true（issue #14）。
  SearchBatch searchChapter(int chapterId, String query,
      {bool caseSensitive = false, int contextChars = 30, int maxHits = 0}) {
    _check();
    final b = _bindings;
    final q = query.toNativeUtf8();
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.searchChapter(_handle, chapterId, q, utf8.encode(query).length,
          caseSensitive ? 1 : 0, contextChars, maxHits, outPtr, outLen);
      if (code != 0) _throwCode(code);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
      final m = jsonDecode(json) as Map<String, dynamic>;
      final hits = ((m['hits'] as List?) ?? const [])
          .map((e) => SearchHit._(
              e['chapter'] as int,
              e['offset'] as int,
              e['len'] as int,
              e['snippet'] as String,
              e['snippetOffset'] as int))
          .toList();
      return SearchBatch._(
          hits, m['scanned'] as int, m['total'] as int, m['done'] as bool);
    } finally {
      malloc.free(q);
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 开一个 BM25 索引构建会话（分步推进，可随时 `close` 放弃）。
  RrkBm25Index buildIndex() {
    _check();
    final b = _bindings;
    final id = b.bm25Open(_handle);
    if (id == 0) throw RrkException(1001, RrkEngine._lastError(b).message);
    return RrkBm25Index._(id);
  }

  /// 关闭（幂等；Finalizer 兜底但请显式调用）。
  void close() {
    if (_closed) return;
    _closed = true;
    final handle = _handle;
    _handle = 0;
    _finalizer.detach(this);
    final b = _b;
    if (b != null && handle != 0) {
      final code = b.close(handle);
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
    }
  }
}

// ---------------------------------------------------------------------------
// 检索会话
// ---------------------------------------------------------------------------

/// 全书检索会话（句柄级）。
///
/// 拉模式：反复 [next] 取批，[SearchBatch.done] 为 true 即扫完；
/// 中途放弃请 [cancel]（真停，不留后台线程）。
class RrkSearchSession {
  RrkSearchSession._(this._id) {
    _finalizer.attach(this, _id, detach: this);
  }

  static final Finalizer<int> _finalizer = Finalizer((id) {
    final b = _b;
    if (b != null && id != 0) b.searchCancel(id);
  });

  int _id;
  bool _closed = false;

  int get id => _id;
  bool get isClosed => _closed;

  void _check() {
    if (_closed || _id == 0) {
      throw RrkException(1004, '检索会话已取消');
    }
  }

  /// 拉取下一批命中（[maxHits] 条以内）。
  SearchBatch next({int maxHits = 50}) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.searchNext(_id, maxHits, outPtr, outLen);
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
      final m = jsonDecode(json) as Map<String, dynamic>;
      final hits = ((m['hits'] as List?) ?? const [])
          .map((e) => SearchHit._(e['chapter'] as int, e['offset'] as int, e['len'] as int,
              e['snippet'] as String, e['snippetOffset'] as int))
          .toList();
      return SearchBatch._(hits, m['scanned'] as int, m['total'] as int, m['done'] as bool);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 取消检索并释放内核侧会话（幂等）。
  void cancel() {
    if (_closed) return;
    _closed = true;
    final id = _id;
    _id = 0;
    _finalizer.detach(this);
    final b = _b;
    if (b != null && id != 0) {
      final code = b.searchCancel(id);
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
    }
  }
}

// ---------------------------------------------------------------------------
// BM25 索引
// ---------------------------------------------------------------------------

/// BM25 索引会话：分步构建 → 拉取字节（宿主落盘）→ 查询排序。
class RrkBm25Index {
  RrkBm25Index._(this._id) {
    _finalizer.attach(this, _id, detach: this);
  }

  static final Finalizer<int> _finalizer = Finalizer((id) {
    final b = _b;
    if (b != null && id != 0) b.bm25Close(id);
  });

  /// 从宿主落盘的索引字节载入（跨启动复用，免重建）。
  static RrkBm25Index load(Uint8List bytes) {
    if (bytes.isEmpty) throw RrkException(1004, '索引字节为空');
    final b = _bindings;
    final src = malloc<Uint8>(bytes.length);
    try {
      src.asTypedList(bytes.length).setAll(0, bytes);
      final id = b.bm25Load(src, bytes.length);
      if (id == 0) throw RrkException(1001, RrkEngine._lastError(b).message);
      return RrkBm25Index._(id);
    } finally {
      malloc.free(src);
    }
  }

  int _id;
  bool _closed = false;

  int get id => _id;
  bool get isClosed => _closed;

  void _check() {
    if (_closed || _id == 0) {
      throw RrkException(1004, '索引会话已关闭');
    }
  }

  /// 推进构建（最多 [maxChapters] 章），返回进度；反复调用直到 `done`。
  Bm25Progress step({int maxChapters = 50}) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.bm25Step(_id, maxChapters, outPtr, outLen);
      if (code != 0) throw RrkException(code, RrkEngine._lastError(b).message);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '{}';
      final m = jsonDecode(json) as Map<String, dynamic>;
      return Bm25Progress._(m['built'] as int, m['total'] as int, m['done'] as bool,
          m['terms'] as int, m['bytes'] as int);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 一步建完（阻塞；宿主想分批/可中断请自己循环 [step]）。
  Bm25Progress buildAll({int chunkChapters = 200}) {
    var p = step(maxChapters: chunkChapters);
    while (!p.done) {
      p = step(maxChapters: chunkChapters);
    }
    return p;
  }

  /// 拉取序列化索引的一个分块：返回 (字节, 下一个 offset)。
  (Uint8List, int) pullChunk({required int offset, int maxBytes = 1 << 20}) {
    _check();
    final b = _bindings;
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    final outNext = malloc<Uint64>();
    try {
      final code = b.bm25Pull(_id, offset, maxBytes, outPtr, outLen, outNext);
      if (code != 0) throw RrkException(code, RrkEngine._lastError(b).message);
      final bytes = RrkEngine._takeBytes(b, outPtr.value, outLen.value) ?? Uint8List(0);
      return (bytes, outNext.value);
    } finally {
      malloc.free(outPtr);
      malloc.free(outLen);
      malloc.free(outNext);
    }
  }

  /// 一次取完整份索引字节（内部按 [chunkBytes] 分块拉取，避免单次大块跨边界）。
  Uint8List pullAll({int chunkBytes = 1 << 20}) {
    final builder = BytesBuilder(copy: false);
    var offset = 0;
    while (true) {
      final (chunk, next) = pullChunk(offset: offset, maxBytes: chunkBytes);
      if (chunk.isEmpty) break;
      builder.add(chunk);
      offset = next;
    }
    return builder.toBytes();
  }

  /// 查询：按 BM25 得分降序返回前 [topK] 章。
  List<Bm25Hit> query(String q, {int topK = 10}) {
    _check();
    final b = _bindings;
    final qp = q.toNativeUtf8();
    final outPtr = malloc<Pointer<Uint8>>();
    final outLen = malloc<IntPtr>();
    try {
      final code = b.bm25Query(_id, qp, utf8.encode(q).length, topK, outPtr, outLen);
      if (code != 0) throw RrkException(code, RrkEngine._lastError(b).message);
      final json = RrkEngine._takeBuffer(b, outPtr.value, outLen.value) ?? '[]';
      return (jsonDecode(json) as List<dynamic>)
          .map((e) => Bm25Hit._(e['chapter'] as int, (e['score'] as num).toDouble()))
          .toList();
    } finally {
      malloc.free(qp);
      malloc.free(outPtr);
      malloc.free(outLen);
    }
  }

  /// 关闭索引会话（释放内存；幂等）。
  void close() {
    if (_closed) return;
    _closed = true;
    final id = _id;
    _id = 0;
    _finalizer.detach(this);
    final b = _b;
    if (b != null && id != 0) {
      final code = b.bm25Close(id);
      if (code != 0) {
        throw RrkException(code, RrkEngine._lastError(b).message);
      }
    }
  }
}
