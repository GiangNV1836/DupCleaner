const tauri = window.__TAURI__;
const roots = [];
let translations = {};
let currentLanguage = "vi";
let currentTheme = "auto";
let appSettings = null;
let drives = [];
let groups = [];
const expandedGroups = new Map();
const selectedFileIds = new Set();
const selectedFiles = new Map();
let bulkKeepRule = null;
let latestSummary = null;
let cleanupPlan = null;
let groupsNeedRescan = false;
let groupsPage = 0;
let groupsTotal = 0;
let folderTreeNodes = [];
let currentFolderTreePath = "";
let actionLogPage = 0;
let actionLogTotal = 0;
const groupsPageSize = 50;
const groupFilesPageSize = 50;
const actionLogPageSize = 50;
let groupLoadGeneration = 0;
let groupRenderFrame = null;
let directoryFilterTimer;
let activeScanId = null;
let lastCompletedScanId = null;
let scanPaused = false;
let progressSample = null;
let unlistenProgress;
let unlistenFinished;
let previewPath = null;
let renamePlan = null;

const $ = (selector) => document.querySelector(selector);
const t = (key) => translations[key] || key;

async function loadLanguage(language) {
  currentLanguage = language;
  const response = await fetch(`./i18n/${language}.json`);
  if (!response.ok) throw new Error(`Could not load ${language} translations.`);
  translations = await response.json();
  document.documentElement.lang = language;
  document.querySelectorAll("[data-i18n]").forEach((element) => {
    element.textContent = t(element.dataset.i18n);
  });
  document.querySelectorAll("[data-i18n-placeholder]").forEach((element) => {
    element.placeholder = t(element.dataset.i18nPlaceholder);
  });
  document.querySelectorAll("[data-i18n-aria-label]").forEach((element) => {
    element.setAttribute("aria-label", t(element.dataset.i18nAriaLabel));
  });
  $("#pause-scan").textContent = scanPaused ? t("resumeScan") : t("pauseScan");
  renderRoots();
  renderDrives();
  renderGroups();
  renderSelectionBar();
  if (latestSummary) renderStats(latestSummary);
}

function setTheme(theme) {
  currentTheme = theme;
  document.documentElement.dataset.theme = theme;
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const unitIndex = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / 1024 ** unitIndex;
  return `${value.toLocaleString(currentLanguage, { maximumFractionDigits: unitIndex ? 1 : 0 })} ${units[unitIndex]}`;
}

function formatDuration(seconds) {
  const value = Math.max(0, Math.floor(seconds));
  if (value < 60) return t("durationSeconds").replace("{value}", String(value));
  const minutes = Math.floor(value / 60);
  if (minutes < 60) return t("durationMinutes").replace("{value}", String(minutes));
  return t("durationHours").replace("{value}", String(Math.floor(minutes / 60)));
}

function showError(message) {
  const alert = $("#error-message");
  alert.textContent = message;
  alert.classList.remove("notice-success");
  alert.classList.remove("hidden");
}

function showNotice(message) {
  const alert = $("#error-message");
  alert.textContent = message;
  alert.classList.add("notice-success");
  alert.classList.remove("hidden");
}

function clearError() {
  $("#error-message").classList.add("hidden");
  $("#error-message").classList.remove("notice-success");
}

function addRoot(path) {
  const normalized = String(path || "").trim().replace(/^["']|["']$/g, "");
  if (!normalized || roots.some((root) => root.path.toLowerCase() === normalized.toLowerCase())) return;
  roots.push({ path: normalized, enabled: true });
  renderRoots();
  $("#start-scan").disabled = !roots.some((root) => root.enabled);
}

function renderRoots() {
  const list = $("#root-list");
  list.replaceChildren();
  roots.forEach((root, index) => {
    const item = document.createElement("li");
    item.className = "root-item";
    const indicator = document.createElement("span");
    indicator.className = `root-indicator${root.enabled ? "" : " disabled"}`;
    const path = document.createElement("span");
    path.className = "root-path";
    path.title = root.path;
    path.textContent = root.path;
    const toggle = document.createElement("button");
    toggle.className = "root-toggle";
    toggle.type = "button";
    toggle.textContent = root.enabled ? t("rootOn") : t("rootOff");
    toggle.setAttribute("aria-pressed", String(root.enabled));
    toggle.addEventListener("click", () => {
      root.enabled = !root.enabled;
      renderRoots();
      $("#start-scan").disabled = !roots.some((entry) => entry.enabled);
    });
    const remove = document.createElement("button");
    remove.className = "icon-button";
    remove.type = "button";
    remove.textContent = "×";
    remove.title = t("remove");
    remove.setAttribute("aria-label", t("remove"));
    remove.addEventListener("click", () => {
      roots.splice(index, 1);
      renderRoots();
      $("#start-scan").disabled = !roots.some((entry) => entry.enabled);
    });
    item.append(indicator, path, toggle, remove);
    list.append(item);
  });
  const recentRoots = $("#recent-roots");
  recentRoots.replaceChildren();
  for (const path of appSettings?.recentRoots || []) {
    const option = document.createElement("option");
    option.value = path;
    recentRoots.append(option);
  }
}

function renderDrives() {
  const list = $("#drive-list");
  list.replaceChildren();
  for (const drive of drives) {
    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.disabled = !drive.scanAllowed;
    button.title = drive.scanAllowed ? drive.path : t("systemDriveBlocked");
    const name = document.createElement("strong");
    name.textContent = `${drive.path} · ${t(`drive${drive.kind[0].toUpperCase()}${drive.kind.slice(1)}`)}`;
    const capacity = document.createElement("span");
    if (drive.error) {
      capacity.textContent = `${t("driveCapacityUnavailable")}: ${drive.error}`;
    } else {
      capacity.textContent = t("driveCapacity")
        .replace("{available}", formatBytes(drive.availableBytes))
        .replace("{total}", formatBytes(drive.totalBytes));
    }
    button.append(name, capacity);
    button.addEventListener("click", () => addRoot(drive.path));
    item.append(button);
    list.append(item);
  }
}

function applyScanPreferences(scan) {
  $("#scan-mode").value = scan.mode || "content";
  $("#min-size").value = scan.minSize ?? 1;
  $("#max-size").value = scan.maxSize ?? "";
  $("#include-hidden").checked = Boolean(scan.includeHidden);
  $("#max-depth").value = scan.maxDepth ?? "";
  $("#exclude-dirs").value = (scan.excludeDirs || []).join("\n");
  $("#exclude-globs").value = (scan.excludeGlobs || []).join(", ");
  $("#custom-extensions").value = (scan.customExtensions || []).join(", ");
  $("#modified-from").value = dateForInput(scan.modifiedFrom);
  $("#modified-to").value = dateForInput(scan.modifiedTo);
  const selectedKinds = new Set(scan.kinds || []);
  document.querySelectorAll('input[name="scan-kind"]').forEach((input) => {
    input.checked = selectedKinds.has(input.value);
  });
}

function dateForInput(timestamp) {
  if (timestamp === null || timestamp === undefined) return "";
  const date = new Date(Number(timestamp));
  if (!Number.isFinite(date.getTime())) return "";
  const pad = (value) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function renderStats(result) {
  latestSummary = result;
  const stats = {
    files: result?.filesScanned || 0,
    groups: result?.duplicateGroups || 0,
    duplicates: result?.duplicateFiles || 0,
    reclaimable: formatBytes(result?.reclaimableBytes || 0),
  };
  $("#stat-files").textContent = stats.files.toLocaleString(currentLanguage);
  $("#stat-groups").textContent = stats.groups.toLocaleString(currentLanguage);
  $("#stat-reclaimable").textContent = stats.reclaimable;
  $("#dashboard-files").textContent = stats.files.toLocaleString(currentLanguage);
  $("#dashboard-groups").textContent = stats.groups.toLocaleString(currentLanguage);
  $("#dashboard-duplicates").textContent = stats.duplicates.toLocaleString(currentLanguage);
  $("#dashboard-reclaimable").textContent = stats.reclaimable;
  renderKindStats(result?.byKind || []);
  renderTopDirectories(result?.topDirs || []);
}

function renderKindStats(items) {
  const container = $("#dashboard-kind-stats");
  container.replaceChildren();
  const maximum = Math.max(1, ...items.map((item) => item.reclaimableBytes || 0));
  for (const item of items) {
    const row = document.createElement("div");
    row.className = "kind-stat";
    const label = document.createElement("span");
    label.textContent = t(`kind${item.kind[0].toUpperCase()}${item.kind.slice(1)}`);
    const track = document.createElement("div");
    track.className = "kind-stat-track";
    const bar = document.createElement("span");
    bar.style.width = `${Math.max(0, Math.min(100, (item.reclaimableBytes / maximum) * 100))}%`;
    track.append(bar);
    track.setAttribute("role", "img");
    track.setAttribute("aria-label", `${label.textContent}: ${formatBytes(item.reclaimableBytes)}`);
    const value = document.createElement("strong");
    value.textContent = formatBytes(item.reclaimableBytes);
    row.append(label, track, value);
    container.append(row);
  }
}

function renderTopDirectories(items) {
  const container = $("#dashboard-top-dirs");
  container.replaceChildren();
  for (const item of items) {
    const row = document.createElement("li");
    const contents = document.createElement("div");
    contents.className = "top-dir-row";
    const path = document.createElement("span");
    path.className = "top-dir-path";
    path.title = item.path;
    path.textContent = item.path;
    const count = document.createElement("span");
    count.className = "top-dir-count";
    count.textContent = `${item.duplicateFiles.toLocaleString(currentLanguage)} ${t("duplicateFiles").toLocaleLowerCase(currentLanguage)}`;
    contents.append(path, count);
    row.append(contents);
    container.append(row);
  }
}

function renderProgress(progress) {
  const card = $("#progress-card");
  card.classList.remove("hidden");
  $("#progress-count").textContent = Number(progress.filesSeen || 0).toLocaleString(currentLanguage);
  $("#progress-phase").textContent = progress.phase === "paused"
    ? t("scanPhasePaused")
    : progress.phase === "compare" ? t("scanPhaseCompare")
      : progress.phase === "verify" ? t("scanPhaseVerify")
        : progress.phase === "complete" ? t("scanPhaseComplete") : t("scanPhaseEnumerate");
  const processed = Number(progress.candidatesProcessed || 0);
  const total = Number(progress.candidates || 0);
  const count = progress.phase === "enumerate"
    ? total.toLocaleString(currentLanguage)
    : `${processed.toLocaleString(currentLanguage)} / ${total.toLocaleString(currentLanguage)}`;
  $("#progress-detail").textContent = `${formatBytes(progress.bytesSeen || 0)} · ${t("candidateFiles")}: ${count}`;
  const progressValue = progress.phase === "enumerate" ? Number(progress.filesSeen || 0) : processed;
  const now = performance.now();
  let speed = 0;
  if (
    progressSample?.phase === progress.phase
    && progressValue >= progressSample.value
    && progressValue > progressSample.value
  ) {
    speed = (progressValue - progressSample.value)
      / Math.max((now - progressSample.at) / 1000, 0.001);
  }
  progressSample = { phase: progress.phase, value: progressValue, at: now };
  const remaining = progress.phase !== "enumerate" && speed > 0 && total > processed
    ? formatDuration((total - processed) / speed)
    : t("unknownDuration");
  $("#progress-metrics").textContent = t("progressMetrics")
    .replace("{elapsed}", formatDuration(Number(progress.elapsedMs || 0) / 1000))
    .replace("{speed}", Math.round(speed).toLocaleString(currentLanguage))
    .replace("{remaining}", remaining);
}

function renderGroups() {
  const container = $("#groups-list");
  const viewport = $("#groups-viewport");
  container.replaceChildren();
  const filtersActive = Boolean(
    $("#group-search").value.trim()
      || $("#group-kind").value
      || $("#group-directory").value.trim()
      || $("#group-min-size").value
      || $("#group-max-size").value,
  );
  $("#groups-empty").classList.toggle("hidden", groupsTotal > 0);
  $("#groups-empty-title").textContent = t(
    filtersActive ? "searchNoResults" : "groupsEmptyTitle",
  );
  $("#groups-empty-description").textContent = filtersActive
    ? ""
    : t("groupsEmptyText");
  $("#group-summary").textContent = groupsTotal
    ? `${groupsTotal.toLocaleString(currentLanguage)} ${t("duplicateGroups")}`
    : "";
  $("#groups-stale-notice").classList.toggle("hidden", !groupsNeedRescan);
  const pageCount = Math.max(1, Math.ceil(groupsTotal / groupsPageSize));
  $("#groups-page-info").textContent = t("pageOf")
    .replace("{page}", String(groupsPage + 1))
    .replace("{pages}", String(pageCount));
  $("#groups-previous").disabled = groupsPage <= 0;
  $("#groups-next").disabled = groupsPage + 1 >= pageCount;
  $(".group-pagination").classList.toggle("hidden", groupsTotal <= groupsPageSize);

  const positions = [];
  let contentHeight = 0;
  for (const group of groups) {
    const fileState = expandedGroups.get(group.id);
    const rowHeight = 140
      + (fileState ? fileState.files.length * 28 + (fileState.total > groupFilesPageSize ? 42 : 0) : 0)
      + (fileState?.loading ? 28 : 0);
    positions.push({ top: contentHeight, height: rowHeight });
    contentHeight += rowHeight + 12;
  }
  container.style.height = `${Math.max(contentHeight - 12, 0)}px`;
  const viewTop = Math.max(0, viewport.scrollTop - 200);
  const viewBottom = viewport.scrollTop + (viewport.clientHeight || 600) + 200;

  for (const [index, group] of groups.entries()) {
    const position = positions[index];
    if (position.top + position.height < viewTop || position.top > viewBottom) continue;
    const article = document.createElement("article");
    article.className = "card group-card";
    article.style.top = `${position.top}px`;
    const heading = document.createElement("div");
    heading.className = "group-heading";
    const details = document.createElement("div");
    const title = document.createElement("h3");
    title.textContent = group.verified
      ? `${formatBytes(group.size)} · ${group.fileCount} ${t("groupCopies")}`
      : `${t("sameNameCandidates")} · ${group.fileCount} ${t("groupCopies")}`;
    const hash = document.createElement("p");
    hash.className = "hash-label";
    hash.textContent = group.verified ? group.hash : t("unverifiedNameMatch");
    details.append(title, hash);
    const reclaimable = document.createElement("strong");
    reclaimable.className = "reclaimable-label";
    reclaimable.textContent = `${formatBytes(group.reclaimableBytes)} ${t("recoverable").toLocaleLowerCase(currentLanguage)}`;
    heading.append(details, reclaimable);
    article.append(heading);
    const fileState = expandedGroups.get(group.id);
    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "group-files-toggle";
    toggle.textContent = fileState
      ? t("hideGroupFiles")
      : `${t("showGroupFiles")} (${group.fileCount})`;
    toggle.setAttribute("aria-expanded", String(Boolean(fileState)));
    toggle.addEventListener("click", () => toggleGroupFiles(group));
    article.append(toggle);
    if (fileState) {
      if (fileState.loading) {
        const loading = document.createElement("p");
        loading.className = "muted";
        loading.textContent = t("loadingFiles");
        article.append(loading);
      }
      const fileList = document.createElement("ul");
      fileList.className = "file-list";
      for (const file of fileState.files) {
        const row = document.createElement("li");
        const select = document.createElement("input");
        select.type = "checkbox";
        select.className = "file-select";
        select.checked = selectedFileIds.has(file.id);
        select.disabled = groupsNeedRescan;
        select.setAttribute("aria-label", t("selectFileForCleanup").replace("{path}", file.path));
        select.addEventListener("change", () => {
          if (select.checked) {
            selectedFileIds.add(file.id);
            selectedFiles.set(file.id, { path: file.path, verified: group.verified });
          } else {
            selectedFileIds.delete(file.id);
            selectedFiles.delete(file.id);
          }
          renderSelectionBar();
        });
        const filePath = document.createElement("span");
        filePath.className = "file-path";
        filePath.title = file.path;
        filePath.textContent = file.path;
        if (file.extensionMismatch) {
          const warning = document.createElement("span");
          warning.className = "signature-warning";
          warning.textContent = t("fileSignatureMismatch")
            .replace("{signature}", file.signature || "");
          warning.title = warning.textContent;
          row.append(select, filePath, warning);
        } else {
          row.append(select, filePath);
        }
        const actions = document.createElement("div");
        actions.className = "file-actions";
        const preview = document.createElement("button");
        preview.type = "button";
        preview.textContent = "◉";
        preview.title = t("filePreview");
        preview.setAttribute("aria-label", t("filePreview"));
        preview.addEventListener("click", () => previewFile(file.path));
        const reveal = document.createElement("button");
        reveal.type = "button";
        reveal.textContent = "⌖";
        reveal.title = t("openLocation");
        reveal.setAttribute("aria-label", t("openLocation"));
        reveal.addEventListener("click", () => revealFile(file.path));
        const copy = document.createElement("button");
        copy.type = "button";
        copy.textContent = "⧉";
        copy.title = file.path;
        copy.setAttribute("aria-label", t("pathCopied"));
        copy.addEventListener("click", async () => {
          try {
            await navigator.clipboard.writeText(file.path);
            showNotice(t("pathCopied"));
            setTimeout(clearError, 1500);
          } catch (error) {
            showError(String(error));
          }
        });
        actions.append(preview, reveal, copy);
        row.append(actions);
        fileList.append(row);
      }
      article.append(fileList);
      if (fileState.total > groupFilesPageSize && !fileState.loading) {
        const filePagination = document.createElement("div");
        filePagination.className = "file-pagination";
        const previous = document.createElement("button");
        previous.type = "button";
        previous.className = "button button-quiet";
        previous.textContent = t("previousPage");
        previous.disabled = fileState.page <= 0;
        previous.addEventListener("click", () => loadGroupFilePage(group.id, fileState.page - 1));
        const pageInfo = document.createElement("span");
        pageInfo.textContent = t("pageOf")
          .replace("{page}", String(fileState.page + 1))
          .replace("{pages}", String(Math.ceil(fileState.total / groupFilesPageSize)));
        const next = document.createElement("button");
        next.type = "button";
        next.className = "button button-quiet";
        next.textContent = t("nextPage");
        next.disabled = (fileState.page + 1) * groupFilesPageSize >= fileState.total;
        next.addEventListener("click", () => loadGroupFilePage(group.id, fileState.page + 1));
        filePagination.append(previous, pageInfo, next);
        article.append(filePagination);
      }
    }
    container.append(article);
  }
  renderSelectionBar();
}

function renderSelectionBar() {
  const bar = $("#selection-bar");
  if (!bar) return;
  const count = selectedFileIds.size;
  bar.classList.toggle("hidden", count === 0 && !bulkKeepRule);
  $("#selected-file-count").textContent = bulkKeepRule
    ? t("bulkRuleSelected")
    : t("selectedFiles").replace("{count}", count.toLocaleString(currentLanguage));
  $("#review-cleanup-plan").disabled =
    (count === 0 && !bulkKeepRule)
    || Boolean(activeScanId)
    || groupsNeedRescan
    || [...selectedFileIds].some((id) => selectedFiles.get(id)?.verified !== true);
  $("#rename-selected").disabled = count === 0 || Boolean(activeScanId) || groupsNeedRescan;
  const externalTools = appSettings?.externalTools || [];
  $("#external-tool-control").classList.toggle("hidden", externalTools.length === 0 || count === 0);
  $("#run-external-tool").classList.toggle("hidden", externalTools.length === 0);
  $("#run-external-tool").disabled = count === 0 || Boolean(activeScanId) || groupsNeedRescan;
  const permanentOption = $('#cleanup-action option[value="permanent"]');
  if (permanentOption) {
    permanentOption.disabled = appSettings?.cleanup?.allowPermanentDelete !== true;
    if (permanentOption.disabled && $("#cleanup-action").value === "permanent") {
      $("#cleanup-action").value = appSettings?.cleanup?.defaultAction || "recycle";
    }
  }
  const folderPlanButton = $("#review-folder-cleanup-plan");
  if (folderPlanButton) {
    folderPlanButton.disabled = Boolean(activeScanId)
      || groupsNeedRescan
      || Number(latestSummary?.duplicateGroups || 0) === 0;
  }
  const deleteAll = $("#delete-all-in-target");
  if (deleteAll) {
    deleteAll.disabled = $("#folder-cleanup-direction").value !== "deleteInTarget";
  }
}

function renderCleanupPlan(plan) {
  cleanupPlan = plan;
  const actionText = t(`action${plan.action[0].toUpperCase()}${plan.action.slice(1)}`);
  $("#cleanup-plan-summary").textContent = t("cleanupPlanSummary")
    .replace("{count}", plan.totalFiles.toLocaleString(currentLanguage))
    .replace("{bytes}", formatBytes(plan.reclaimableBytes))
    .replace("{action}", actionText);
  const list = $("#cleanup-plan-items");
  list.replaceChildren();
  const warningList = $("#cleanup-plan-warnings");
  warningList.replaceChildren();
  for (const warning of plan.warnings || []) {
    const row = document.createElement("li");
    row.textContent = warning === "RECYCLE_BIN_MAY_NOT_BE_AVAILABLE"
      ? t("recycleBinMayBeUnavailable")
      : warning;
    warningList.append(row);
  }
  warningList.classList.toggle("hidden", warningList.childElementCount === 0);
  for (const item of plan.items) {
    const row = document.createElement("li");
    row.textContent = t("planItemPair")
      .replace("{path}", item.path)
      .replace("{keepPath}", item.keepPath);
    list.append(row);
  }
  $("#cleanup-result").classList.add("hidden");
  $("#cleanup-failures").replaceChildren();
  $("#cleanup-failures").classList.add("hidden");
  $("#rescan-notice").classList.add("hidden");
  $("#execute-cleanup-plan").disabled = false;
  $("#cleanup-dialog").showModal();
}

async function loadActionLog(page = actionLogPage) {
  if (!tauri?.core?.invoke) return;
  const result = await tauri.core.invoke("get_action_log", {
    page,
    pageSize: actionLogPageSize,
  });
  actionLogPage = result.page;
  actionLogTotal = result.total;
  const rows = $("#action-log-rows");
  rows.replaceChildren();
  for (const entry of result.entries) {
    const row = document.createElement("tr");
    const time = document.createElement("td");
    time.textContent = new Date(Number(entry.createdAtMs)).toLocaleString(currentLanguage);
    const action = document.createElement("td");
    action.textContent = t(`action${entry.action[0].toUpperCase()}${entry.action.slice(1)}`);
    const status = document.createElement("td");
    status.textContent = t({
      pending: "logPending",
      succeeded: "logSucceeded",
      failed: "logFailed",
    }[entry.status] || "logPending");
    const path = document.createElement("td");
    path.textContent = entry.path;
    const error = document.createElement("td");
    error.textContent = entry.error || "";
    row.append(time, action, status, path, error);
    rows.append(row);
  }
  const pageCount = Math.max(1, Math.ceil(actionLogTotal / actionLogPageSize));
  $("#action-log-page-info").textContent = t("pageOf")
    .replace("{page}", String(actionLogPage + 1))
    .replace("{pages}", String(pageCount));
  $("#action-log-previous").disabled = actionLogPage <= 0;
  $("#action-log-next").disabled = actionLogPage + 1 >= pageCount;
}

function renderFolderTree() {
  const list = $("#folder-tree-list");
  const treemap = $("#folder-treemap");
  list.replaceChildren();
  treemap.replaceChildren();
  const currentPath = $("#folder-tree-path").value.trim();
  $("#folder-tree-current").textContent = currentFolderTreePath || currentPath;
  $("#folder-tree-empty").classList.toggle("hidden", folderTreeNodes.length > 0);
  const parentPath = getParentPath(currentFolderTreePath);
  $("#folder-tree-up").disabled = !parentPath;

  const namespace = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(namespace, "svg");
  svg.setAttribute("viewBox", "0 0 1000 220");
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("aria-label", t("folderTreeHeading"));
  const total = folderTreeNodes.reduce((sum, node) => sum + Number(node.duplicateBytes || 0), 0);
  let x = 0;
  const colors = ["#4c83e6", "#7d67dd", "#1a9b79", "#d18b24", "#cf5e70", "#357f9d"];
  for (const [index, node] of folderTreeNodes.entries()) {
    const ratio = total ? Number(node.duplicateBytes || 0) / total : 1 / folderTreeNodes.length;
    const width = index === folderTreeNodes.length - 1 ? 1000 - x : 1000 * ratio;
    const rect = document.createElementNS(namespace, "rect");
    rect.setAttribute("x", String(x));
    rect.setAttribute("y", "0");
    rect.setAttribute("width", String(Math.max(width, 0)));
    rect.setAttribute("height", "220");
    rect.setAttribute("fill", colors[index % colors.length]);
    rect.setAttribute("stroke", "var(--surface)");
    rect.setAttribute("stroke-width", "3");
    rect.setAttribute("tabindex", "0");
    rect.setAttribute("role", "button");
    rect.setAttribute("aria-label", `${node.name}: ${formatBytes(node.duplicateBytes)}`);
    const title = document.createElementNS(namespace, "title");
    title.textContent = `${node.name} · ${formatBytes(node.duplicateBytes)}`;
    rect.append(title);
    rect.addEventListener("click", () => loadFolderTree(node.path));
    rect.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") loadFolderTree(node.path);
    });
    svg.append(rect);
    x += width;

    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.className = "folder-tree-node";
    button.addEventListener("click", () => loadFolderTree(node.path));
    const name = document.createElement("strong");
    name.textContent = node.name;
    const details = document.createElement("span");
    details.textContent = t("folderTreeNode")
      .replace("{count}", Number(node.duplicateFiles || 0).toLocaleString(currentLanguage))
      .replace("{bytes}", formatBytes(node.duplicateBytes || 0));
    button.append(name, details);
    item.append(button);
    list.append(item);
  }
  if (folderTreeNodes.length) treemap.append(svg);
}

function getParentPath(path) {
  const normalized = path.replace(/[\\/]+$/, "");
  const separator = Math.max(normalized.lastIndexOf("/"), normalized.lastIndexOf("\\"));
  if (separator < 0) return "";
  if (separator === 0) return normalized.slice(0, 1);
  if (separator === 2 && /^[a-z]:/i.test(normalized)) return normalized.slice(0, 3);
  return normalized.slice(0, separator);
}

async function loadFolderTree(path) {
  const target = String(path || "").trim();
  if (!target || !tauri?.core?.invoke) return;
  try {
    const children = await tauri.core.invoke("get_children", { path: target });
    currentFolderTreePath = target;
    $("#folder-tree-path").value = target;
    folderTreeNodes = children;
    renderFolderTree();
  } catch (error) {
    showError(`${t("folderTreeLoadError")} ${String(error)}`);
  }
}

async function exportDuplicateGroups(format) {
  const status = $("#export-status");
  const errorMessage = $("#export-error");
  status.classList.add("hidden");
  errorMessage.classList.add("hidden");
  const buttons = [$("#export-groups-csv"), $("#export-groups-json")];
  buttons.forEach((button) => {
    button.disabled = true;
  });
  try {
    const result = await tauri.core.invoke("export_list", { format });
    status.textContent = t("exportComplete")
      .replace("{count}", result.records.toLocaleString(currentLanguage))
      .replace("{path}", result.path);
    status.classList.remove("hidden");
  } catch (error) {
    errorMessage.textContent = `${t("exportFailed")}: ${String(error)}`;
    errorMessage.classList.remove("hidden");
  } finally {
    buttons.forEach((button) => {
      button.disabled = false;
    });
  }
}

async function previewFile(path) {
  if (!tauri?.core?.invoke) return;
  try {
    const preview = await tauri.core.invoke("preview_file", { path });
    previewPath = path;
    $("#preview-file-path").textContent = path;
    const image = $("#preview-image");
    const text = $("#preview-text");
    image.classList.add("hidden");
    text.classList.add("hidden");
    if (preview.kind === "image") {
      image.src = tauri.core.convertFileSrc
        ? tauri.core.convertFileSrc(path)
        : `asset://localhost/${encodeURIComponent(path)}`;
      image.alt = path;
      image.classList.remove("hidden");
    } else {
      text.textContent = preview.text || "";
      text.classList.remove("hidden");
    }
    $("#preview-dialog").showModal();
  } catch (error) {
    showError(String(error));
  }
}

async function revealFile(path) {
  if (!tauri?.core?.invoke) return;
  try {
    await tauri.core.invoke("reveal_file", { path });
  } catch (error) {
    showError(String(error));
  }
}

async function openFile(path) {
  if (!tauri?.core?.invoke) return;
  try {
    await tauri.core.invoke("open_file", { path });
  } catch (error) {
    showError(String(error));
  }
}

async function reviewCleanupPlan() {
  if (!selectedFileIds.size && !bulkKeepRule) return;
  if (activeScanId) {
    showError(t("scanInProgress"));
    return;
  }
  try {
    const preferredDirs = $("#preferred-directories").value
      .split(/\r?\n/)
      .map((path) => path.trim())
      .filter(Boolean);
    const ruleRequest = bulkKeepRule
      ? {
          keep: bulkKeepRule,
          preferredDirs,
        }
      : null;
    const plan = await tauri.core.invoke("build_plan", {
      request: {
        mode: bulkKeepRule ? "rule" : "manual",
        deleteFileIds: [...selectedFileIds],
        rule: ruleRequest,
        action: $("#cleanup-action").value,
        allowPermanentDelete: appSettings?.cleanup?.allowPermanentDelete === true,
      },
    });
    renderCleanupPlan(plan);
  } catch (error) {
    showError(String(error));
  }
}

async function reviewFolderCleanupPlan() {
  const target = $("#folder-cleanup-target").value.trim();
  if (!target) {
    showError(t("folderTargetRequired"));
    return;
  }
  if (activeScanId) {
    showError(t("scanInProgress"));
    return;
  }
  if (groupsNeedRescan || Number(latestSummary?.duplicateGroups || 0) === 0) return;
  try {
    const cleanup = appSettings?.cleanup || {};
    const plan = await tauri.core.invoke("build_plan", {
      request: {
        mode: "folder",
        deleteFileIds: [],
        rule: null,
        folder: {
          target,
          direction: $("#folder-cleanup-direction").value,
          deleteAllInTarget: $("#delete-all-in-target").checked,
        },
        action: cleanup.defaultAction || "recycle",
        allowPermanentDelete: cleanup.allowPermanentDelete === true,
      },
    });
    renderCleanupPlan(plan);
  } catch (error) {
    showError(String(error));
  }
}

async function executeCleanupPlan() {
  if (!cleanupPlan) return;
  const permanentDeleteConfirmed = cleanupPlan.action === "permanent"
    && window.confirm(t("permanentConfirmation"));
  if (cleanupPlan.action === "permanent" && !permanentDeleteConfirmed) return;
  $("#execute-cleanup-plan").disabled = true;
  try {
    const result = await tauri.core.invoke("execute_plan", {
      planId: cleanupPlan.planId,
      permanentDeleteConfirmed,
    });
    const message = result.failed.length
      ? t("cleanupPartial")
        .replace("{executed}", result.executed.toLocaleString(currentLanguage))
        .replace("{failed}", result.failed.length.toLocaleString(currentLanguage))
      : t("cleanupSucceeded").replace("{count}", result.executed.toLocaleString(currentLanguage));
    $("#cleanup-result").textContent = message;
    $("#cleanup-result").classList.remove("hidden");
    const failures = $("#cleanup-failures");
    failures.replaceChildren();
    for (const failure of result.failed) {
      const row = document.createElement("li");
      row.textContent = `${failure.path} — ${failure.code}: ${failure.message}`;
      failures.append(row);
    }
    failures.classList.toggle("hidden", result.failed.length === 0);
    $("#rescan-notice").classList.toggle("hidden", result.executed === 0);
    if (result.executed > 0) groupsNeedRescan = true;
    selectedFileIds.clear();
    selectedFiles.clear();
    bulkKeepRule = null;
    $("#keep-rule").value = "";
    renderGroups();
  } catch (error) {
    $("#execute-cleanup-plan").disabled = false;
    showError(String(error));
  }
}

function optionalInteger(selector) {
  const raw = $(selector).value.trim();
  if (!raw) return null;
  const value = Number(raw);
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new Error(t("invalidNumber"));
  }
  return value;
}

function localDateStart(value) {
  return value ? new Date(`${value}T00:00:00`).getTime() : null;
}

function localDateEnd(value) {
  const start = localDateStart(value);
  if (start === null) return null;
  const nextDay = new Date(start);
  nextDay.setDate(nextDay.getDate() + 1);
  return nextDay.getTime() - 1;
}

function groupQuery(page) {
  const minSize = optionalInteger("#group-min-size");
  const maxSize = optionalInteger("#group-max-size");
  return {
    page,
    pageSize: groupsPageSize,
    text: $("#group-search").value.trim() || null,
    dir: $("#group-directory").value.trim() || null,
    minSize,
    maxSize,
    kind: $("#group-kind").value || null,
    sort: $("#group-sort").value,
  };
}

async function loadGroupPage(page = groupsPage) {
  if (!tauri?.core?.invoke) return;
  const generation = ++groupLoadGeneration;
  expandedGroups.clear();
  const result = await tauri.core.invoke("get_groups", { query: groupQuery(page) });
  if (generation !== groupLoadGeneration) return;
  $("#groups-viewport").scrollTop = 0;
  groupsPage = result.page;
  groupsTotal = result.total;
  groups = result.groups;
  renderGroups();
}

async function loadGroupFilePage(groupId, page) {
  const state = expandedGroups.get(groupId);
  if (!state || state.loading) return;
  state.loading = true;
  renderGroups();
  try {
    const result = await tauri.core.invoke("get_group_files", {
      groupId,
      page,
      pageSize: groupFilesPageSize,
    });
    if (expandedGroups.get(groupId) !== state) return;
    state.files = result.files;
    state.total = result.total;
    state.page = result.page;
    state.loading = false;
    renderGroups();
  } catch (error) {
    if (expandedGroups.get(groupId) !== state) return;
    state.loading = false;
    showError(String(error));
    renderGroups();
  }
}

function toggleGroupFiles(group) {
  if (expandedGroups.has(group.id)) {
    expandedGroups.delete(group.id);
    renderGroups();
    return;
  }
  expandedGroups.set(group.id, { files: [], page: -1, total: group.fileCount, loading: false });
  loadGroupFilePage(group.id, 0);
}

async function loadSavedResults() {
  if (!tauri?.core?.invoke) return;
  const result = await tauri.core.invoke("get_summary");
  if (!result) return;
  renderStats(result);
  $("#dashboard-empty-card").classList.add("hidden");
  await loadGroupPage(0);
}

async function loadSettings() {
  if (!tauri?.core?.invoke) {
    await loadLanguage(currentLanguage);
    return;
  }
  appSettings = await tauri.core.invoke("get_settings");
  currentLanguage = appSettings.language;
  currentTheme = appSettings.theme;
  $("#language-select").value = currentLanguage;
  $("#cleanup-action").value = appSettings.cleanup?.defaultAction || "recycle";
  $("#default-cleanup-action").value = appSettings.cleanup?.defaultAction || "recycle";
  $("#allow-permanent-delete").checked = appSettings.cleanup?.allowPermanentDelete === true;
  $("#protected-directories").value = (appSettings.cleanup?.protectedDirs || []).join("\n");
  $('#default-cleanup-action option[value="permanent"]').disabled =
    !$("#allow-permanent-delete").checked;
  setTheme(currentTheme);
  applyScanPreferences(appSettings.scan || {});
  renderRoots();
  await loadLanguage(currentLanguage);
  renderExternalTools();
}

function renderExternalTools() {
  const tools = appSettings?.externalTools || [];
  const toolList = $("#external-tool-list");
  const select = $("#external-tool-select");
  if (!toolList || !select) return;
  toolList.replaceChildren();
  select.replaceChildren();
  for (const [index, tool] of tools.entries()) {
    const option = document.createElement("option");
    option.value = tool.name;
    option.textContent = tool.name;
    select.append(option);

    const row = document.createElement("li");
    const name = document.createElement("span");
    name.textContent = `${tool.name} — ${tool.executable}`;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "button button-quiet";
    remove.textContent = t("removeExternalTool");
    remove.addEventListener("click", () => removeExternalTool(index));
    row.append(name, remove);
    toolList.append(row);
  }
  renderSelectionBar();
}

async function addExternalTool() {
  const name = $("#external-tool-name").value.trim();
  const executable = $("#external-tool-executable").value.trim();
  const argumentsList = $("#external-tool-arguments").value
    .split(/\r?\n/)
    .filter((argument) => argument.trim().length > 0);
  if (!name || !executable || !argumentsList.some((argument) => argument.includes("{path}"))) {
    showError(t("externalToolRequired"));
    return;
  }
  const externalTools = [...(appSettings?.externalTools || []), { name, executable, arguments: argumentsList }];
  const updated = { ...appSettings, externalTools };
  await tauri.core.invoke("save_settings", { settings: updated });
  appSettings = updated;
  $("#external-tool-name").value = "";
  $("#external-tool-executable").value = "";
  $("#external-tool-arguments").value = "";
  renderExternalTools();
  showNotice(t("settingsSaved"));
}

async function removeExternalTool(index) {
  const externalTools = [...(appSettings?.externalTools || [])];
  externalTools.splice(index, 1);
  const updated = { ...appSettings, externalTools };
  await tauri.core.invoke("save_settings", { settings: updated });
  appSettings = updated;
  renderExternalTools();
}

function renameRequestsFromSelection() {
  const pattern = $("#rename-pattern").value;
  return [...selectedFiles.values()].map(({ path }, index) => {
    const filename = path.slice(Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1);
    const extensionStart = filename.lastIndexOf(".");
    const hasExtension = extensionStart > 0;
    const name = hasExtension ? filename.slice(0, extensionStart) : filename;
    const extension = hasExtension ? filename.slice(extensionStart) : "";
    const newName = pattern
      .replaceAll("{name}", name)
      .replaceAll("{ext}", extension)
      .replaceAll("{index}", String(index + 1));
    return { path, newName };
  });
}

async function previewRename() {
  const requests = renameRequestsFromSelection();
  const plan = await tauri.core.invoke("rename_preview", { requests });
  renamePlan = plan;
  const list = $("#rename-preview-list");
  list.replaceChildren();
  for (const item of plan.items) {
    const row = document.createElement("li");
    row.textContent = t("renamePair")
      .replace("{path}", item.path)
      .replace("{targetPath}", item.targetPath);
    list.append(row);
  }
  $("#rename-result").classList.add("hidden");
  $("#apply-rename").disabled = plan.items.length === 0;
}

async function applyRename() {
  if (!renamePlan) return;
  const result = await tauri.core.invoke("rename_apply", { plan: renamePlan });
  const outcome = $("#rename-result");
  outcome.textContent = result.failed.length
    ? `${t("renameSucceeded").replace("{count}", String(result.executed))} ${result.failed.map((item) => `${item.path}: ${item.error}`).join("; ")}`
    : t("renameSucceeded").replace("{count}", result.executed.toLocaleString(currentLanguage));
  outcome.classList.remove("hidden");
  $("#apply-rename").disabled = true;
  groupsNeedRescan = true;
  selectedFileIds.clear();
  selectedFiles.clear();
  renamePlan = null;
  renderSelectionBar();
  loadActionLog(actionLogPage).catch((error) => showError(String(error)));
}

async function sendSelectionToExternalTool() {
  const toolName = $("#external-tool-select").value;
  const paths = [...selectedFiles.values()].map((file) => file.path);
  const count = await tauri.core.invoke("run_external_tool", { toolName, paths });
  showNotice(t("externalToolStarted").replace("{count}", count.toLocaleString(currentLanguage)));
}

async function saveSettings() {
  if (!appSettings || !tauri?.core?.invoke) return;
  const updated = { ...appSettings, language: currentLanguage, theme: currentTheme };
  await tauri.core.invoke("save_settings", { settings: updated });
  appSettings = updated;
}

async function saveCleanupSettings() {
  const allowPermanentDelete = $("#allow-permanent-delete").checked;
  let defaultAction = $("#default-cleanup-action").value;
  if (!allowPermanentDelete && defaultAction === "permanent") {
    defaultAction = "recycle";
    $("#default-cleanup-action").value = defaultAction;
  }
  const cleanup = {
    ...(appSettings?.cleanup || {}),
    defaultAction,
    allowPermanentDelete,
    protectedDirs: $("#protected-directories").value
      .split(/\r?\n/)
      .map((path) => path.trim())
      .filter(Boolean),
  };
  const updated = { ...appSettings, cleanup };
  await tauri.core.invoke("save_settings", { settings: updated });
  appSettings = updated;
  $("#cleanup-action").value = defaultAction;
  $('#default-cleanup-action option[value="permanent"]').disabled = !allowPermanentDelete;
  renderSelectionBar();
}

async function refreshDrives() {
  if (!tauri?.core?.invoke) return;
  drives = await tauri.core.invoke("list_drives");
  renderDrives();
}

async function handleFinished(completion) {
  if (completion.storageError) {
    throw new Error(`${t("storageError")} ${completion.storageError}`);
  }
  const result = completion.summary;
  if (!result) throw new Error(t("storageError"));
  groupsNeedRescan = false;
  selectedFileIds.clear();
  selectedFiles.clear();
  renderSelectionBar();
  renderStats(result);
  $("#dashboard-empty-card").classList.add("hidden");
  await loadGroupPage(0);
  $("#progress-card").classList.add("hidden");
  $("#progress-bar").value = 100;
  scanPaused = false;
  $("#pause-scan").textContent = t("pauseScan");
  activeScanId = null;
  clearError();
  const notices = [];
  if (result.cancelled) notices.push(t("scanCancelled"));
  if (result.errors?.length) {
    notices.push(`${t("scanErrors")} (${result.errors.length}):`);
    notices.push(...result.errors.slice(0, 5));
  }
  if (notices.length) showError(notices.join("\n"));
}

async function startScan() {
  clearError();
  const selectedRoots = roots.filter((root) => root.enabled).map((root) => root.path);
  if (!selectedRoots.length) {
    showError(t("noRoots"));
    return;
  }
  if (!tauri?.core?.invoke) {
    showError(t("noDesktop"));
    return;
  }
  let minSize;
  let maxSize;
  let maxDepth;
  try {
    minSize = optionalInteger("#min-size");
    maxSize = optionalInteger("#max-size");
    maxDepth = optionalInteger("#max-depth");
    if (maxSize !== null && minSize !== null && maxSize < minSize) {
      throw new Error(t("sizeRangeError"));
    }
  } catch (error) {
    showError(String(error));
    return;
  }
  $("#start-scan").disabled = true;
  progressSample = null;
  $("#progress-card").classList.remove("hidden");
  $("#progress-bar").removeAttribute("value");
  try {
    if (unlistenProgress) unlistenProgress();
    if (unlistenFinished) unlistenFinished();
    unlistenProgress = await tauri.event.listen("scan-progress", (event) => {
      if (activeScanId && event.payload.scanId !== activeScanId) return;
      activeScanId ||= event.payload.scanId;
      renderSelectionBar();
      renderProgress(event.payload.payload);
    });
    unlistenFinished = await tauri.event.listen("scan-finished", (event) => {
      if (activeScanId && event.payload.scanId !== activeScanId) return;
      activeScanId ||= event.payload.scanId;
      lastCompletedScanId = event.payload.scanId;
      handleFinished(event.payload.payload)
        .catch((error) => showError(String(error)))
        .finally(() => {
          activeScanId = null;
          renderSelectionBar();
          scanPaused = false;
          $("#pause-scan").textContent = t("pauseScan");
          $("#progress-card").classList.add("hidden");
          $("#start-scan").disabled = !roots.some((root) => root.enabled);
        });
    });
    const scanId = await tauri.core.invoke("start_scan", {
      options: {
        roots: selectedRoots,
        mode: $("#scan-mode").value,
        minSize: minSize ?? 1,
        maxSize,
        includeHidden: $("#include-hidden").checked,
        maxDepth,
        excludeDirs: $("#exclude-dirs").value.split(/\r?\n/).map((value) => value.trim()).filter(Boolean),
        excludeGlobs: $("#exclude-globs").value.split(",").map((value) => value.trim()).filter(Boolean),
        customExtensions: $("#custom-extensions").value.split(",").map((value) => value.trim()).filter(Boolean),
        modifiedFrom: localDateStart($("#modified-from").value),
        modifiedTo: localDateEnd($("#modified-to").value),
        kinds: [...document.querySelectorAll('input[name="scan-kind"]:checked')].map((input) => input.value),
      },
    });
    appSettings = await tauri.core.invoke("get_settings");
    renderRoots();
    if (lastCompletedScanId !== scanId) activeScanId = scanId;
    renderSelectionBar();
  } catch (error) {
    showError(`${t("scanError")} ${String(error)}`);
    $("#progress-card").classList.add("hidden");
    $("#start-scan").disabled = !roots.some((root) => root.enabled);
  }
}

document.querySelectorAll(".nav-item").forEach((button) => {
  button.addEventListener("click", () => {
    document.querySelectorAll(".nav-item").forEach((item) => item.classList.toggle("active", item === button));
    document.querySelectorAll(".view-panel").forEach((panel) => panel.classList.toggle("active", panel.id === `view-${button.dataset.view}`));
    $("#page-title").textContent = button.querySelector("span:last-child").textContent;
    if (button.dataset.view === "action-log") {
      loadActionLog(0).catch((error) => showError(String(error)));
    } else if (button.dataset.view === "folder-tree") {
      const path = $("#folder-tree-path").value.trim() || appSettings?.recentRoots?.[0] || "";
      if (path) loadFolderTree(path);
    }
  });
});

document.querySelectorAll("[data-go-scan]").forEach((button) => {
  button.addEventListener("click", () => document.querySelector('[data-view="scan"]').click());
});

$("#path-form").addEventListener("submit", (event) => {
  event.preventDefault();
  addRoot($("#path-input").value);
  $("#path-input").value = "";
  $("#path-input").focus();
});

$("#add-folder").addEventListener("click", async () => {
  if (!tauri?.dialog?.open) {
    showError(t("noDesktop"));
    return;
  }
  try {
    const selected = await tauri.dialog.open({ directory: true, multiple: true, title: t("scanLocations") });
    if (Array.isArray(selected)) selected.forEach(addRoot);
    else if (selected) addRoot(selected);
    $("#start-scan").disabled = !roots.some((root) => root.enabled);
  } catch (error) {
    showError(`${t("browseError")} ${String(error)}`);
  }
});

$("#select-exclude-dirs").addEventListener("click", async () => {
  if (!tauri?.dialog?.open) {
    showError(t("noDesktop"));
    return;
  }
  try {
    const selected = await tauri.dialog.open({
      directory: true,
      multiple: true,
      title: t("chooseExcludedFolders"),
    });
    const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
    const current = $("#exclude-dirs").value.split(/\r?\n/).map((path) => path.trim()).filter(Boolean);
    const unique = new Map(current.map((path) => [path.toLowerCase(), path]));
    paths.forEach((path) => unique.set(path.toLowerCase(), path));
    $("#exclude-dirs").value = [...unique.values()].join("\n");
  } catch (error) {
    showError(`${t("browseError")} ${String(error)}`);
  }
});

$("#start-scan").addEventListener("click", startScan);
$("#pause-scan").addEventListener("click", async () => {
  try {
    const command = scanPaused ? "resume_scan" : "pause_scan";
    await tauri.core.invoke(command);
    scanPaused = !scanPaused;
    progressSample = null;
    $("#pause-scan").textContent = scanPaused ? t("resumeScan") : t("pauseScan");
    if (scanPaused) $("#progress-phase").textContent = t("scanPhasePaused");
  } catch (error) {
    showError(String(error));
  }
});
$("#cancel-scan").addEventListener("click", async () => {
  try {
    await tauri.core.invoke("cancel_scan");
  } catch (error) {
    showError(String(error));
  }
});
$("#group-search").addEventListener("input", () => loadGroupPage(0).catch((error) => showError(String(error))));
$("#group-kind").addEventListener("change", () => loadGroupPage(0).catch((error) => showError(String(error))));
$("#group-sort").addEventListener("change", () => loadGroupPage(0).catch((error) => showError(String(error))));
$("#group-directory").addEventListener("input", () => {
  clearTimeout(directoryFilterTimer);
  directoryFilterTimer = setTimeout(
    () => loadGroupPage(0).catch((error) => showError(String(error))),
    250,
  );
});
$("#group-min-size").addEventListener("change", () => loadGroupPage(0).catch((error) => showError(String(error))));
$("#group-max-size").addEventListener("change", () => loadGroupPage(0).catch((error) => showError(String(error))));
$("#groups-previous").addEventListener("click", () => loadGroupPage(groupsPage - 1).catch((error) => showError(String(error))));
$("#groups-next").addEventListener("click", () => loadGroupPage(groupsPage + 1).catch((error) => showError(String(error))));
$("#groups-viewport").addEventListener("scroll", () => {
  if (groupRenderFrame !== null) return;
  groupRenderFrame = requestAnimationFrame(() => {
    groupRenderFrame = null;
    renderGroups();
  });
});
$("#review-cleanup-plan").addEventListener("click", () => reviewCleanupPlan());
$("#review-folder-cleanup-plan").addEventListener("click", () => reviewFolderCleanupPlan());
$("#folder-cleanup-direction").addEventListener("change", renderSelectionBar);
$("#choose-folder-cleanup-target").addEventListener("click", async () => {
  if (!tauri?.dialog?.open) {
    showError(t("noDesktop"));
    return;
  }
  try {
    const selected = await tauri.dialog.open({
      directory: true,
      multiple: false,
      title: t("folderTarget"),
    });
    $("#load-folder-tree").addEventListener("click", () => {
      loadFolderTree($("#folder-tree-path").value).catch((error) => showError(String(error)));
    });
    $("#choose-folder-tree-path").addEventListener("click", async () => {
      if (!tauri?.dialog?.open) {
        showError(t("noDesktop"));
        return;
      }
      try {
        const selected = await tauri.dialog.open({
          directory: true,
          multiple: false,
          title: t("folderTreeRoot"),
        });
        if (selected) {
          $("#folder-tree-path").value = selected;
          loadFolderTree(selected);
        }
      } catch (error) {
        showError(`${t("browseError")} ${String(error)}`);
      }
    });
    $("#folder-tree-up").addEventListener("click", () => {
      const parent = getParentPath(currentFolderTreePath);
      if (parent) loadFolderTree(parent);
    });
    if (selected) $("#folder-cleanup-target").value = selected;
  } catch (error) {
    showError(`${t("browseError")} ${String(error)}`);
  }
});
$("#export-groups-csv").addEventListener("click", () => exportDuplicateGroups("csv"));
$("#export-groups-json").addEventListener("click", () => exportDuplicateGroups("json"));
$("#clear-selection").addEventListener("click", () => {
  selectedFileIds.clear();
  selectedFiles.clear();
  bulkKeepRule = null;
  $("#keep-rule").value = "";
  renderGroups();
});
$("#keep-rule").addEventListener("change", () => {
  bulkKeepRule = $("#keep-rule").value || null;
  selectedFileIds.clear();
  selectedFiles.clear();
  renderSelectionBar();
});
$("#rename-selected").addEventListener("click", () => {
  renamePlan = null;
  $("#rename-preview-list").replaceChildren();
  $("#apply-rename").disabled = true;
  $("#rename-result").classList.add("hidden");
  $("#rename-dialog").showModal();
});
$("#preview-rename").addEventListener("click", () => {
  previewRename().catch((error) => showError(String(error)));
});
$("#apply-rename").addEventListener("click", () => {
  applyRename().catch((error) => showError(String(error)));
});
$("#close-rename-dialog").addEventListener("click", () => $("#rename-dialog").close());
$("#cancel-rename").addEventListener("click", () => $("#rename-dialog").close());
$("#run-external-tool").addEventListener("click", () => {
  sendSelectionToExternalTool().catch((error) => showError(String(error)));
});
$("#choose-external-tool").addEventListener("click", async () => {
  if (!tauri?.dialog?.open) {
    showError(t("noDesktop"));
    return;
  }
  try {
    const path = await tauri.dialog.open({
      directory: false,
      multiple: false,
      filters: [{ name: "Executable", extensions: ["exe"] }],
    });
    if (path) $("#external-tool-executable").value = path;
  } catch (error) {
    showError(`${t("browseError")} ${String(error)}`);
  }
});
$("#add-external-tool").addEventListener("click", () => {
  addExternalTool().catch((error) => showError(`${t("settingsSaveError")} ${String(error)}`));
});
$("#execute-cleanup-plan").addEventListener("click", () => {
  executeCleanupPlan().catch((error) => showError(String(error)));
});
$("#cancel-cleanup-plan").addEventListener("click", () => $("#cleanup-dialog").close());
$("#close-cleanup-dialog").addEventListener("click", () => $("#cleanup-dialog").close());
$("#close-preview-dialog").addEventListener("click", () => $("#preview-dialog").close());
$("#preview-open-location").addEventListener("click", () => {
  if (previewPath) revealFile(previewPath).catch((error) => showError(String(error)));
});
$("#preview-open-file").addEventListener("click", () => {
  if (previewPath) openFile(previewPath).catch((error) => showError(String(error)));
});
$("#refresh-action-log").addEventListener("click", () => loadActionLog().catch((error) => showError(String(error))));
$("#action-log-previous").addEventListener("click", () => loadActionLog(actionLogPage - 1).catch((error) => showError(String(error))));
$("#action-log-next").addEventListener("click", () => loadActionLog(actionLogPage + 1).catch((error) => showError(String(error))));
$("#allow-permanent-delete").addEventListener("change", () => {
  const permanentOption = $('#default-cleanup-action option[value="permanent"]');
  permanentOption.disabled = !$("#allow-permanent-delete").checked;
  if (permanentOption.disabled && $("#default-cleanup-action").value === "permanent") {
    $("#default-cleanup-action").value = "recycle";
  }
});
$("#save-cleanup-settings").addEventListener("click", () => {
  saveCleanupSettings()
    .then(() => showNotice(t("settingsSaved")))
    .catch((error) => showError(`${t("settingsSaveError")} ${String(error)}`));
});
$("#language-select").addEventListener("change", (event) => {
  currentLanguage = event.target.value;
  Promise.all([loadLanguage(currentLanguage), saveSettings()])
    .then(() => renderExternalTools())
    .catch((error) => showError(`${t("settingsSaveError")} ${String(error)}`));
  if ($("#view-action-log").classList.contains("active")) {
    loadActionLog(actionLogPage).catch((error) => showError(String(error)));
  }
});
$("#theme-toggle").addEventListener("click", () => {
  setTheme(currentTheme === "light" ? "dark" : currentTheme === "dark" ? "auto" : "light");
  saveSettings().catch((error) => showError(`${t("settingsSaveError")} ${String(error)}`));
});
$("#refresh-drives").addEventListener("click", () => {
  refreshDrives().catch((error) => showError(`${t("drivesLoadError")} ${String(error)}`));
});

if (tauri?.event?.listen) {
  tauri.event.listen("external-drop", (event) => {
    const paths = Array.isArray(event.payload) ? event.payload : event.payload?.paths || [];
    paths.forEach(addRoot);
    $("#start-scan").disabled = !roots.some((root) => root.enabled);
  });
}

$("#about-version").textContent = $("#version").textContent.replace(/^v/, "");
if (tauri?.core?.invoke) {
  Promise.all([loadSettings(), loadSavedResults(), refreshDrives()])
    .catch((error) => showError(String(error)));
  tauri.core.invoke("get_version").then((version) => {
      $("#version").textContent = `v${version}`;
      $("#about-version").textContent = version;
    })
    .catch((error) => showError(String(error)));
} else {
  loadLanguage(currentLanguage).catch((error) => showError(String(error)));
}
