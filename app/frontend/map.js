// joyrunst frontend map bridge — standalone vanilla JS (no build step).
// Exposes imperative Leaflet operations on window.JoyrunstMap (with a legacy
// window.RunstMap alias) so Leptos (wasm) can drive the map via js_sys::Function.
// Expects window.L from leaflet.js loaded ahead of this script in index.html.
//
// Lifecycle: page-level singleton map. Initialized once; switching sessions
// updates overlays via setRoute/setPlayback without destroying the map instance.
// Colors track the Ember design tokens in docs/design/DESIGN.md.
//
// API:
//   JoyrunstMap.init(divId, callbacks, options?) -> boolean
//     callbacks: {onClick(lat,lng), onDragEnd(index,lat,lng), onRightClick(index),
//                 onTileError(message), onTileFallback(theme), onConnectivity(online)}
//     options: {theme: "dark"|"light"}
//   JoyrunstMap.setRoute(pointsJson, fit?)   // [{lat,lng}, ...] JSON string or array
//   JoyrunstMap.getRoute() -> string
//   JoyrunstMap.setView(lat, lng, zoom)
//   JoyrunstMap.setPlayback(lat, lng)
//   JoyrunstMap.clearPlayback()
//   JoyrunstMap.setMode("view"|"edit")
//   JoyrunstMap.setTiles("dark"|"light")
//   JoyrunstMap.fitRoute()
//   JoyrunstMap.invalidateSize()
//   JoyrunstMap.destroy()
(function () {
  "use strict";

  var ACCENT = "#ff6a1a";
  var DANGER = "#e5484d";
  var TILE_ERROR_NOTICE = 3;

  // CARTO dark_all now requires an API key (unkeyed tiles watermark "API KEY REQUIRED").
  // Dark mode therefore uses OSM tiles with a CSS inversion filter scoped to
  // .leaflet-tile-pane (.map-dark-tiles) so routes and markers stay uninverted.
  var OSM_TILES = {
    url: "https://tile.openstreetmap.org/{z}/{x}/{y}.png",
    options: {
      maxZoom: 19,
      attribution:
        '&copy; <a href="https://www.openstreetmap.org/copyright">' +
        "OpenStreetMap</a> contributors",
    },
  };

  var state = null;
  var listenersInstalled = false;

  function leaflet() {
    if (!window.L) {
      throw new Error("Leaflet is not loaded (window.L is undefined)");
    }
    return window.L;
  }

  function callback(name) {
    return state && typeof state.callbacks[name] === "function"
      ? state.callbacks[name]
      : function () {};
  }

  function parsePoints(pointsJson) {
    var values = pointsJson;
    if (typeof values === "string") {
      try {
        values = JSON.parse(values);
      } catch (error) {
        values = [];
      }
    }
    if (!Array.isArray(values)) {
      return [];
    }
    var points = [];
    for (var i = 0; i < values.length; i += 1) {
      var value = values[i] || {};
      var lat = Number(value.lat);
      var lng = Number(value.lng);
      if (isFinite(lat) && isFinite(lng)) {
        points.push({ lat: lat, lng: lng });
      }
    }
    return points;
  }

  // L.CircleMarker is not draggable; use a divIcon L.Marker for circular dot
  // visuals with native drag semantics (styled via tokens in styles.css).
  // Keep .runst-route-dot class name stable for GUI test selectors.
  function dotIcon() {
    return L.divIcon({
      className: "runst-route-dot",
      iconSize: [18, 18],
      iconAnchor: [9, 9],
      html: '<div class="runst-route-dot-inner"></div>',
    });
  }

  function installConnectivityListeners() {
    if (listenersInstalled) {
      return;
    }
    listenersInstalled = true;
    window.addEventListener("online", function () {
      callback("onConnectivity")(true);
    });
    window.addEventListener("offline", function () {
      callback("onConnectivity")(false);
    });
  }

  function applyTileTheme(theme) {
    if (!state) {
      return;
    }
    var next = theme === "light" ? "light" : "dark";
    state.theme = next;
    if (!state.tileLayer) {
      var L = leaflet();
      var layer = L.tileLayer(OSM_TILES.url, OSM_TILES.options);
      layer.on("tileerror", function () {
        if (!state || state.tileLayer !== layer) {
          return;
        }
        state.tileErrors += 1;
        if (state.tileErrors >= TILE_ERROR_NOTICE && !state.tileErrorNotified) {
          state.tileErrorNotified = true;
          callback("onTileError")("Map tiles failed to load — check network and retry");
        }
      });
      layer.on("tileload", function () {
        if (!state || state.tileLayer !== layer) {
          return;
        }
        if (state.tileErrorNotified) {
          state.tileErrorNotified = false;
          state.tileErrors = 0;
          callback("onTileError")("");
        }
      });
      layer.addTo(state.map);
      state.tileLayer = layer;
    }
    var container = state.map.getContainer();
    container.classList.toggle("map-dark-tiles", next === "dark");
    container.classList.toggle("map-fallback-light", next === "light");
  }

  function setRouteMarkersDraggable(editable) {
    if (!state) {
      return;
    }
    for (var i = 0; i < state.markers.length; i += 1) {
      var marker = state.markers[i];
      if (editable && marker.dragging) {
        marker.dragging.enable();
      } else if (!editable && marker.dragging) {
        marker.dragging.disable();
      }
    }
  }

  window.JoyrunstMap = {
    init: function (divId, callbacks, options) {
      var L = leaflet();

      if (state) {
        try {
          state.map.remove();
        } catch (error) {
          /* ignore stale map */
        }
        state = null;
      }

      var container = document.getElementById(divId);
      if (!container) {
        return false;
      }

      var map = L.map(container, {
        zoomControl: true,
        attributionControl: true,
      }).setView([22.9303, 113.8585], 17);

      state = {
        map: map,
        callbacks: callbacks || {},
        layer: L.layerGroup().addTo(map),
        playback: null,
        points: [],
        markers: [],
        editing: false,
        theme: "dark",
        tileLayer: null,
        tileErrors: 0,
        tileErrorNotified: false,
      };
      applyTileTheme((options && options.theme) || "dark");

      map.on("click", function (event) {
        if (!state || !state.editing) {
          return;
        }
        callback("onClick")(event.latlng.lat, event.latlng.lng);
      });

      installConnectivityListeners();
      callback("onConnectivity")(navigator.onLine !== false);

      // Re-measure after layout settles when container was just mounted into the DOM.
      window.setTimeout(function () {
        if (state && state.map === map) {
          map.invalidateSize();
        }
      }, 60);

      return true;
    },

    setRoute: function (pointsJson, fit) {
      if (!state) {
        return;
      }
      var L = leaflet();
      var points = parsePoints(pointsJson);
      state.points = points;
      state.markers = [];
      state.layer.clearLayers();

      if (!points.length) {
        return;
      }

      var latlngs = [];
      for (var i = 0; i < points.length; i += 1) {
        latlngs.push([points[i].lat, points[i].lng]);
      }

      L.polyline(latlngs, { color: ACCENT, weight: 4, opacity: 0.9 }).addTo(
        state.layer,
      );

      points.forEach(function (point, index) {
        var marker = L.marker([point.lat, point.lng], {
          icon: dotIcon(),
          draggable: state.editing,
          bubblingMouseEvents: false,
          keyboard: false,
          title: "Point " + (index + 1) + " (drag to move / right-click to delete)",
        });
        marker.on("dragend", function (event) {
          if (!state || !state.editing) {
            return;
          }
          var latlng = event.target.getLatLng();
          callback("onDragEnd")(index, latlng.lat, latlng.lng);
        });
        marker.on("contextmenu", function (event) {
          if (event.originalEvent) {
            event.originalEvent.preventDefault();
          }
          if (!state || !state.editing) {
            return;
          }
          callback("onRightClick")(index);
        });
        marker.addTo(state.layer);
        state.markers.push(marker);
      });

      // Only refit viewport when explicitly requested so edits do not hijack pan/zoom.
      if (fit === true) {
        var bounds = L.latLngBounds(latlngs);
        if (bounds.isValid()) {
          state.map.fitBounds(bounds, { padding: [40, 40], maxZoom: 18 });
        }
      }
    },

    getRoute: function () {
      return JSON.stringify(state ? state.points : []);
    },

    setView: function (lat, lng, zoom) {
      if (!state) {
        return;
      }
      var latitude = Number(lat);
      var longitude = Number(lng);
      var level = Number(zoom);
      if (!isFinite(latitude) || !isFinite(longitude)) {
        return;
      }
      state.map.setView(
        [latitude, longitude],
        isFinite(level) ? level : state.map.getZoom(),
      );
    },

    setPlayback: function (lat, lng) {
      if (!state) {
        return;
      }
      var latitude = Number(lat);
      var longitude = Number(lng);
      if (!isFinite(latitude) || !isFinite(longitude)) {
        return;
      }
      var L = leaflet();
      if (!state.playback) {
        state.playback = L.circleMarker([latitude, longitude], {
          radius: 7,
          color: "#ffffff",
          weight: 2,
          fillColor: DANGER,
          fillOpacity: 1,
        }).addTo(state.map);
        state.playback.bindTooltip("Current position", { permanent: false });
      } else {
        state.playback.setLatLng([latitude, longitude]);
      }
    },

    clearPlayback: function () {
      if (!state || !state.playback) {
        return;
      }
      state.map.removeLayer(state.playback);
      state.playback = null;
    },

    setMode: function (mode) {
      if (!state) {
        return;
      }
      state.editing = mode === "edit";
      state.map.getContainer().classList.toggle("map-editing", state.editing);
      setRouteMarkersDraggable(state.editing);
    },

    setTiles: function (theme) {
      applyTileTheme(theme);
    },

    fitRoute: function () {
      if (!state || !state.points.length) {
        return;
      }
      var L = leaflet();
      var latlngs = state.points.map(function (point) {
        return [point.lat, point.lng];
      });
      var bounds = L.latLngBounds(latlngs);
      if (bounds.isValid()) {
        state.map.fitBounds(bounds, { padding: [40, 40], maxZoom: 18 });
      }
    },

    invalidateSize: function () {
      if (state) {
        state.map.invalidateSize();
      }
    },

    destroy: function () {
      if (!state) {
        return;
      }
      try {
        state.map.remove();
      } catch (error) {
        /* ignore */
      }
      state = null;
    },
  };

  // Backward-compatible alias preserved for existing GUI tests and callers.
  window.RunstMap = window.JoyrunstMap;
})();
