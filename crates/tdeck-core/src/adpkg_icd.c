/*
 * TermuxDeck AdrenoTools ICD wrapper.
 *
 * AdrenoTools driver libraries export only `HMI` dynamically; every Vulkan
 * entrypoint is a *local* symbol in `.symtab`. This wrapper exports the two
 * Khronos ICD entrypoints, loads the driver named by TDECK_ADPKG_PATH, resolves
 * the driver's local entrypoints from its ELF symbol table (or `dlsym` first)
 * and jumps to them.
 *
 * It also exports the AHardwareBuffer_* symbols. The wrapper is symlinked as
 * `libnativewindow.so` because Termux cannot load `/system/lib64/libnativewindow.so`
 * (its DT_VERNEED on `libbinder_ndk.so` is unsatisfiable in a shell process).
 *
 * This file must build with clang on Bionic: no C++, no external libraries.
 */

#include <dlfcn.h>
#include <elf.h>
#include <link.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define EXPORT __attribute__((visibility("default")))

typedef void *(*TdeckGetInstanceProcAddr)(void *instance, const char *name);
typedef uint32_t (*TdeckNegotiate)(uint32_t *version);

EXPORT void *vk_icdGetInstanceProcAddr(void *instance, const char *name);
EXPORT uint32_t vk_icdNegotiateLoaderICDInterfaceVersion(uint32_t *version);

static TdeckGetInstanceProcAddr g_get_proc;
static TdeckNegotiate g_negotiate;
static int g_initialised; /* 0 = not yet, 1 = tried (success stored in g_get_proc) */

static void *g_library;
static void *g_hal_device; /* hwvulkan_device_t, kept alive for process lifetime */
static int g_hal_tried;
static void *g_hal_enum;
static void *g_hal_create;
static TdeckGetInstanceProcAddr g_hal_gipa;

static int name_matches(const char *name, uint64_t available, const char *target) {
    size_t length = strlen(target);
    if (available <= (uint64_t)length) {
        return 0;
    }
    return memcmp(name, target, length) == 0 && name[length] == '\0';
}

/* Parse `.symtab` / `.dynsym` from the file on disk for the three symbols we
 * care about. Returns 1 when the ELF was parsed far enough to trust values. */
static int parse_elf_symbols(const char *path, uint64_t *vk_icd, uint64_t *negotiate,
                             uint64_t *hmi) {
    FILE *file = fopen(path, "rb");
    if (!file) {
        return 0;
    }
    if (fseek(file, 0, SEEK_END) != 0) {
        fclose(file);
        return 0;
    }
    long length = ftell(file);
    if (length <= 0) {
        fclose(file);
        return 0;
    }
    if (fseek(file, 0, SEEK_SET) != 0) {
        fclose(file);
        return 0;
    }
    unsigned char *data = (unsigned char *)malloc((size_t)length);
    if (!data) {
        fclose(file);
        return 0;
    }
    size_t got = fread(data, 1, (size_t)length, file);
    fclose(file);
    if (got != (size_t)length) {
        free(data);
        return 0;
    }

    uint64_t total = (uint64_t)length;
    Elf64_Ehdr header;
    int parsed = 0;
    if (total < sizeof(header)) {
        free(data);
        return 0;
    }
    memcpy(&header, data, sizeof(header));
    if (memcmp(header.e_ident, ELFMAG, SELFMAG) != 0 ||
        header.e_ident[EI_CLASS] != ELFCLASS64 ||
        header.e_ident[EI_DATA] != ELFDATA2LSB ||
        header.e_ident[EI_VERSION] != EV_CURRENT || header.e_shoff == 0 ||
        header.e_shnum == 0 || header.e_shentsize < sizeof(Elf64_Shdr)) {
        free(data);
        return 0;
    }
    if (header.e_shoff > total ||
        (uint64_t)header.e_shnum * (uint64_t)header.e_shentsize >
            total - header.e_shoff) {
        free(data);
        return 0;
    }

    for (uint64_t index = 0; index < (uint64_t)header.e_shnum; index++) {
        uint64_t section_offset =
            header.e_shoff + index * (uint64_t)header.e_shentsize;
        Elf64_Shdr section;
        memcpy(&section, data + section_offset, sizeof(section));
        if (section.sh_type != SHT_SYMTAB && section.sh_type != SHT_DYNSYM) {
            continue;
        }
        if (section.sh_link >= header.e_shnum ||
            section.sh_entsize < sizeof(Elf64_Sym)) {
            continue;
        }
        uint64_t strtab_offset =
            header.e_shoff + (uint64_t)section.sh_link * (uint64_t)header.e_shentsize;
        Elf64_Shdr strtab;
        memcpy(&strtab, data + strtab_offset, sizeof(strtab));
        if (section.sh_offset > total || section.sh_size > total - section.sh_offset ||
            strtab.sh_offset > total || strtab.sh_size > total - strtab.sh_offset) {
            continue;
        }
        uint64_t count = section.sh_size / section.sh_entsize;
        for (uint64_t sym_index = 0; sym_index < count; sym_index++) {
            Elf64_Sym symbol;
            uint64_t offset = section.sh_offset + sym_index * section.sh_entsize;
            memcpy(&symbol, data + offset, sizeof(symbol));
            if (symbol.st_name >= strtab.sh_size) {
                continue;
            }
            const char *name =
                (const char *)(data + strtab.sh_offset + symbol.st_name);
            uint64_t available = strtab.sh_size - symbol.st_name;
            if (name_matches(name, available, "vk_icdGetInstanceProcAddr")) {
                *vk_icd = symbol.st_value;
                parsed = 1;
            } else if (name_matches(name, available,
                                    "vk_icdNegotiateLoaderICDInterfaceVersion")) {
                *negotiate = symbol.st_value;
                parsed = 1;
            } else if (name_matches(name, available, "HMI")) {
                *hmi = symbol.st_value;
                parsed = 1;
            }
        }
    }

    free(data);
    return parsed;
}

struct base_search {
    const char *path;
    uint64_t base;
    uint64_t last_base;
    int found;
    int have_last;
};

static int base_callback(struct dl_phdr_info *info, size_t size, void *data) {
    (void)size;
    struct base_search *search = (struct base_search *)data;
    if (!info->dlpi_name || info->dlpi_name[0] == '\0') {
        return 0;
    }
    search->last_base = (uint64_t)info->dlpi_addr;
    search->have_last = 1;

    size_t wanted = strlen(search->path);
    size_t candidate = strlen(info->dlpi_name);
    if (candidate <= wanted) {
        size_t diff = wanted - candidate;
        if (strcmp(search->path + diff, info->dlpi_name) == 0 &&
            (diff == 0 || search->path[diff - 1] == '/')) {
            search->base = (uint64_t)info->dlpi_addr;
            search->found = 1;
            return 1;
        }
    }
    return 0;
}

/* Load bias of the driver mapping when `HMI` is unavailable for the dlsym trick. */
static uint64_t object_base(const char *path) {
    struct base_search search;
    memset(&search, 0, sizeof(search));
    search.path = path;
    dl_iterate_phdr(base_callback, &search);
    if (search.found) {
        return search.base;
    }
    if (search.have_last) {
        return search.last_base;
    }
    return 0;
}

static void initialise(void) {
    if (g_initialised) {
        return;
    }
    g_initialised = 1;

    const char *path = getenv("TDECK_ADPKG_PATH");
    if (!path || !*path) {
        return;
    }
    void *library = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!library) {
        return;
    }
    g_library = library;

    /* The driver NEEDs `libnativewindow.so`, which is this wrapper: dlsym on
     * the driver therefore also sees *our* exported ICD entrypoints. Always
     * prefer the ELF symbol table over dlsym so we cannot call ourselves. */
    uint64_t vk_icd = 0;
    uint64_t negotiate = 0;
    uint64_t hmi = 0;
    int parsed = parse_elf_symbols(path, &vk_icd, &negotiate, &hmi);

    uint64_t bias = 0;
    if (parsed && hmi) {
        void *hmi_address = dlsym(library, "HMI");
        if (hmi_address) {
            bias = (uint64_t)(uintptr_t)hmi_address - hmi;
        }
    }
    if (!bias) {
        bias = object_base(path);
    }

    if (bias) {
        if (vk_icd) {
            g_get_proc = (TdeckGetInstanceProcAddr)(uintptr_t)(bias + vk_icd);
        }
        if (negotiate) {
            g_negotiate = (TdeckNegotiate)(uintptr_t)(bias + negotiate);
        }
    }

    /* Last resort for drivers that really do export the entrypoints. Reject
     * our own wrapper functions to avoid infinite recursion. */
    if (!g_get_proc) {
        TdeckGetInstanceProcAddr candidate =
            (TdeckGetInstanceProcAddr)dlsym(library, "vk_icdGetInstanceProcAddr");
        if (candidate && (void *)candidate != (void *)&vk_icdGetInstanceProcAddr) {
            g_get_proc = candidate;
        }
    }
    if (!g_negotiate) {
        TdeckNegotiate candidate = (TdeckNegotiate)dlsym(
            library, "vk_icdNegotiateLoaderICDInterfaceVersion");
        if (candidate &&
            (void *)candidate != (void *)&vk_icdNegotiateLoaderICDInterfaceVersion) {
            g_negotiate = candidate;
        }
    }
}

/* --- Android Vulkan HAL bridge -------------------------------------------
 *
 * Newer stripped AdrenoTools builds export only `HMI`, a `hw_module_t`. Its
 * methods->open(hmi, "vk0", &device) returns a `hwvulkan_device_t` whose
 * tail holds the three entrypoints. Open the device lazily, once.
 */

static int plausible_pointer(uintptr_t value) {
    return value > 0x1000 && value < 0x0001000000000000ULL;
}

static void setup_hal(void) {
    if (g_hal_tried) {
        return;
    }
    g_hal_tried = 1;
    if (!g_library) {
        return;
    }
    void *hmi = dlsym(g_library, "HMI");
    if (!hmi) {
        return;
    }
    uintptr_t methods = 0;
    memcpy(&methods, (const char *)hmi + 32, sizeof(methods));
    if (!plausible_pointer(methods)) {
        return;
    }
    uintptr_t open_address = 0;
    memcpy(&open_address, (const void *)methods, sizeof(open_address));
    if (!plausible_pointer(open_address)) {
        return;
    }
    int (*open_module)(const void *, const char *, void **) =
        (int (*)(const void *, const char *, void **))open_address;
    void *device = NULL;
    if (open_module(hmi, "vk0", &device) != 0 || !device) {
        return;
    }
    uintptr_t hal_enum = 0;
    uintptr_t hal_create = 0;
    uintptr_t hal_gipa = 0;
    memcpy(&hal_enum, (const char *)device + 120, sizeof(hal_enum));
    memcpy(&hal_create, (const char *)device + 128, sizeof(hal_create));
    memcpy(&hal_gipa, (const char *)device + 136, sizeof(hal_gipa));
    if (plausible_pointer(hal_enum)) {
        g_hal_enum = (void *)hal_enum;
    }
    if (plausible_pointer(hal_create)) {
        g_hal_create = (void *)hal_create;
    }
    if (plausible_pointer(hal_gipa)) {
        g_hal_gipa = (TdeckGetInstanceProcAddr)hal_gipa;
    }
    g_hal_device = device;
}

EXPORT void *vk_icdGetInstanceProcAddr(void *instance, const char *name) {
    initialise();
    void *result = NULL;
    if (g_get_proc && g_get_proc != &vk_icdGetInstanceProcAddr) {
        result = g_get_proc(instance, name);
    }
    if (result) {
        return result;
    }
    /* Fall back to the Android Vulkan HAL bridge (stripped AdrenoTools
     * drivers export only `HMI`). */
    setup_hal();
    if (name) {
        if (strcmp(name, "vkCreateInstance") == 0 && g_hal_create) {
            return g_hal_create;
        }
        if (strcmp(name, "vkEnumerateInstanceExtensionProperties") == 0 &&
            g_hal_enum) {
            return g_hal_enum;
        }
    }
    if (g_hal_gipa && g_hal_gipa != &vk_icdGetInstanceProcAddr) {
        return g_hal_gipa(instance, name);
    }
    return NULL;
}

EXPORT uint32_t vk_icdNegotiateLoaderICDInterfaceVersion(uint32_t *version) {
    initialise();
    if (g_negotiate && g_negotiate != &vk_icdNegotiateLoaderICDInterfaceVersion) {
        return g_negotiate(version);
    }
    if (version) {
        *version = 5;
    }
    return 0; /* VK_SUCCESS */
}

/* --- AHardwareBuffer shims ------------------------------------------------
 *
 * Only the symbol names and ABI matter: the driver probes these and falls back
 * when they report "not supported". Every call fails or is a no-op.
 */

EXPORT int AHardwareBuffer_allocate(const void *description, void **buffer) {
    (void)description;
    if (buffer) {
        *buffer = NULL;
    }
    return -1;
}

EXPORT void AHardwareBuffer_acquire(void *buffer) { (void)buffer; }

EXPORT void AHardwareBuffer_release(void *buffer) { (void)buffer; }

EXPORT void AHardwareBuffer_describe(const void *buffer, void *description) {
    (void)buffer;
    (void)description;
}

EXPORT int AHardwareBuffer_getNativeHandle(const void *buffer, int32_t *handle) {
    (void)buffer;
    if (handle) {
        *handle = -1;
    }
    return -1;
}

EXPORT int AHardwareBuffer_isSupported(const void *description) {
    (void)description;
    return 0;
}
