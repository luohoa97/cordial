/* The guest's half of guest::xr::tests::each_eye_reaches_the_runtime_unchanged:
 * what an engine does with its views each frame, compiled for aarch64. The
 * caller zeroes *f, so there is no memset to link. */
#include <openxr/openxr.h>

struct frame {
    PFN_xrLocateViews locate;
    PFN_xrEndFrame end;
    XrSession session;
    XrSpace space;
    XrTime time;
    uint64_t one_fov; /* the control: both eyes get the left's field of view */
    XrViewLocateInfo where;
    XrViewState state;
    XrView views[2];
    XrCompositionLayerProjectionView out[2];
    XrCompositionLayerProjection layer;
    const XrCompositionLayerBaseHeader *layers[1];
    XrFrameEndInfo info;
};

XrResult cordial_xr_frame(struct frame *f) {
    uint32_t n = 0;
    f->where.type = XR_TYPE_VIEW_LOCATE_INFO;
    f->where.viewConfigurationType = XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO;
    f->where.displayTime = f->time;
    f->where.space = f->space;
    f->state.type = XR_TYPE_VIEW_STATE;
    f->views[0].type = f->views[1].type = XR_TYPE_VIEW;
    XrResult r = f->locate(f->session, &f->where, &f->state, 2, &n, f->views);
    if (r != XR_SUCCESS || n != 2)
        return r != XR_SUCCESS ? r : XR_ERROR_VALIDATION_FAILURE;
    for (uint32_t i = 0; i < 2; i++) {
        XrCompositionLayerProjectionView *v = &f->out[i];
        v->type = XR_TYPE_COMPOSITION_LAYER_PROJECTION_VIEW;
        v->pose = f->views[i].pose;
        v->fov = f->views[f->one_fov ? 0 : i].fov;
        v->subImage.swapchain = (XrSwapchain)0x5c;
        v->subImage.imageRect.offset.x = 8 * (int)i;
        v->subImage.imageRect.offset.y = 3 + (int)i;
        v->subImage.imageRect.extent.width = 2160 - (int)i;
        v->subImage.imageRect.extent.height = 2100 + (int)i;
        v->subImage.imageArrayIndex = i;
    }
    f->layer.type = XR_TYPE_COMPOSITION_LAYER_PROJECTION;
    f->layer.space = f->space;
    f->layer.viewCount = 2;
    f->layer.views = f->out;
    f->layers[0] = (const XrCompositionLayerBaseHeader *)&f->layer;
    f->info.type = XR_TYPE_FRAME_END_INFO;
    f->info.displayTime = f->time;
    f->info.environmentBlendMode = XR_ENVIRONMENT_BLEND_MODE_OPAQUE;
    f->info.layerCount = 1;
    f->info.layers = f->layers;
    return f->end(f->session, &f->info);
}
