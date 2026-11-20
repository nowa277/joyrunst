// runst 前端地图桥 — 独立 vanilla JS, 不依赖构建工具。
// 职责: 把 Leaflet 的命令式操作收敛到 window.RunstMap, 供 Leptos (wasm) 通过
// js_sys::Function 调用。Leaflet 从 window.L 取 (index.html 先加载 leaflet.js)。
//
// API:
//   RunstMap.init(divId, onClick, onDragEnd, onRightClick) -> boolean
//   RunstMap.setRoute(pointsJson, fit?) // [{lat,lng}, ...]; fit=true 时缩放到路线
//   RunstMap.getRoute() -> string   // JSON 字符串
//   RunstMap.setView(lat, lng, zoom) // 平移/缩放 (地点搜索定位)
//   RunstMap.setPlayback(lat, lng)  // 红色当前位置 marker
//   RunstMap.destroy()
//
// 回调约定:
//   onClick(lat, lng)
//   onDragEnd(index, lat, lng)
//   onRightClick(index)
(function () {
  "use strict";

  var state = null;

  function leaflet() {
    if (!window.L) {
      throw new Error("Leaflet 未加载 (window.L 不存在)");
    }
    return window.L;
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

  // 圆点样式: L.CircleMarker 不支持拖拽, 使用 divIcon 的 L.Marker 提供
  // 圆形外观 + draggable 语义 (Leaflet 的 Path 没有 draggable 选项)。
  function dotIcon() {
    return L.divIcon({
      className: "runst-route-dot",
      iconSize: [18, 18],
      iconAnchor: [9, 9],
      html:
        '<div class="runst-route-dot-inner" ' +
        'style="width:18px;height:18px;border-radius:50%;' +
        "background:#fff;border:3px solid #226ad6;box-sizing:border-box;" +
        '"></div>',
    });
  }

  window.RunstMap = {
    init: function (divId, onClick, onDragEnd, onRightClick) {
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

      L.tileLayer("https://tile.openstreetmap.org/{z}/{x}/{y}.png", {
        maxZoom: 19,
        attribution:
          '&copy; <a href="https://www.openstreetmap.org/copyright">' +
          "OpenStreetMap</a> contributors",
      }).addTo(map);

      var layer = L.layerGroup().addTo(map);

      state = {
        map: map,
        layer: layer,
        playback: null,
        points: [],
        onClick: typeof onClick === "function" ? onClick : function () {},
        onDragEnd: typeof onDragEnd === "function" ? onDragEnd : function () {},
        onRightClick:
          typeof onRightClick === "function" ? onRightClick : function () {},
      };

      map.on("click", function (event) {
        if (!state) {
          return;
        }
        state.onClick(event.latlng.lat, event.latlng.lng);
      });

      // 容器可能刚插入 DOM, 下一帧再校正尺寸。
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
      state.layer.clearLayers();

      if (!points.length) {
        return;
      }

      var latlngs = [];
      for (var i = 0; i < points.length; i += 1) {
        latlngs.push([points[i].lat, points[i].lng]);
      }

      L.polyline(latlngs, { color: "#226ad6", weight: 4, opacity: 0.85 }).addTo(
        state.layer,
      );

      points.forEach(function (point, index) {
        var marker = L.marker([point.lat, point.lng], {
          icon: dotIcon(),
          draggable: true,
          bubblingMouseEvents: false,
          keyboard: false,
          title: "点 " + (index + 1) + " (拖动移动 / 右键删除)",
        });
        marker.on("dragend", function (event) {
          if (!state) {
            return;
          }
          var latlng = event.target.getLatLng();
          state.onDragEnd(index, latlng.lat, latlng.lng);
        });
        marker.on("contextmenu", function (event) {
          if (event.originalEvent) {
            event.originalEvent.preventDefault();
          }
          if (!state) {
            return;
          }
          state.onRightClick(index);
        });
        marker.addTo(state.layer);
      });

      // 只在显式请求时缩放: 编辑中的加点/拖拽不打断用户视角 (RS 同款)。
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
          radius: 9,
          color: "#8f0c0c",
          weight: 3,
          fillColor: "#e23b3b",
          fillOpacity: 0.95,
        }).addTo(state.map);
        state.playback.bindTooltip("当前位置", { permanent: false });
      } else {
        state.playback.setLatLng([latitude, longitude]);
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
})();
