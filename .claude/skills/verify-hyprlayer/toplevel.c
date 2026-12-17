#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <wayland-client.h>
#include "proto.h"
struct h { char *id, *app; };
static void t_closed(void *d, struct ext_foreign_toplevel_handle_v1 *t){}
static void t_done(void *d, struct ext_foreign_toplevel_handle_v1 *t){ struct h *x=d; printf("%s\t%s\n", x->id?x->id:"", x->app?x->app:""); fflush(stdout);}
static void t_title(void *d, struct ext_foreign_toplevel_handle_v1 *t, const char *s){}
static void t_app(void *d, struct ext_foreign_toplevel_handle_v1 *t, const char *s){ struct h *x=d; free(x->app); x->app=strdup(s);}
static void t_id(void *d, struct ext_foreign_toplevel_handle_v1 *t, const char *s){ struct h *x=d; free(x->id); x->id=strdup(s);}
static const struct ext_foreign_toplevel_handle_v1_listener tl={t_closed,t_done,t_title,t_app,t_id};
static void l_top(void *d, struct ext_foreign_toplevel_list_v1 *l, struct ext_foreign_toplevel_handle_v1 *t){ ext_foreign_toplevel_handle_v1_add_listener(t,&tl,calloc(1,sizeof(struct h)));}
static void l_fin(void *d, struct ext_foreign_toplevel_list_v1 *l){}
static const struct ext_foreign_toplevel_list_v1_listener ll={l_top,l_fin};
static struct ext_foreign_toplevel_list_v1 *list;
static void g(void *d, struct wl_registry *r, uint32_t n, const char *i, uint32_t v){ if(!strcmp(i,ext_foreign_toplevel_list_v1_interface.name)){ list=wl_registry_bind(r,n,&ext_foreign_toplevel_list_v1_interface,1); ext_foreign_toplevel_list_v1_add_listener(list,&ll,0);} }
static void gr(void *d, struct wl_registry *r, uint32_t n){}
static const struct wl_registry_listener rl={g,gr};
int main(){ struct wl_display *dp=wl_display_connect(0); if(!dp) return 1; struct wl_registry *r=wl_display_get_registry(dp); wl_registry_add_listener(r,&rl,0); wl_display_roundtrip(dp); wl_display_roundtrip(dp); wl_display_roundtrip(dp); return 0; }
