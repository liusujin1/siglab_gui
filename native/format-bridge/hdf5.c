#include <hdf5.h>
#include <stdint.h>
#include <string.h>

#ifdef VNA_FORMATS_STATIC
#define API
#else
#define API __declspec(dllexport)
#endif

typedef struct { double r, i; } complex_pair;

API int64_t vna_h5_open(const char *path, int writing) {
    H5Eset_auto2(H5E_DEFAULT, NULL, NULL);
    H5PLset_loading_state(0);
    return writing ? H5Fcreate(path, H5F_ACC_TRUNC, H5P_DEFAULT, H5P_DEFAULT)
                   : H5Fopen(path, H5F_ACC_RDONLY, H5P_DEFAULT);
}

API int vna_h5_close(int64_t file) { return H5Fclose(file); }

API int vna_h5_rate(int64_t file, double *rate, int writing) {
    hid_t attr, space = -1;
    int result = -1;
    if (writing) {
        space = H5Screate(H5S_SCALAR);
        if (space < 0) return -1;
        attr = H5Acreate2(file, "sample_rate", H5T_IEEE_F64LE, space, H5P_DEFAULT, H5P_DEFAULT);
    } else {
        attr = H5Aopen(file, "sample_rate", H5P_DEFAULT);
        if (attr >= 0) space = H5Aget_space(attr);
    }
    if (attr >= 0 && space >= 0 && H5Sget_simple_extent_npoints(space) == 1) {
        result = writing ? H5Awrite(attr, H5T_NATIVE_DOUBLE, rate) : H5Aread(attr, H5T_NATIVE_DOUBLE, rate);
    }
    if (attr >= 0) H5Aclose(attr);
    if (space >= 0) H5Sclose(space);
    return result;
}

static hid_t open_child(hid_t group, const char *name, int dataset) {
    H5L_info_t link;
    if (H5Lget_info(group, name, &link, H5P_DEFAULT) < 0 || link.type != H5L_TYPE_HARD) return -1;
    return dataset ? H5Dopen2(group, name, H5P_DEFAULT) : H5Gopen2(group, name, H5P_DEFAULT);
}

API int64_t vna_h5_group(int64_t parent, const char *name, int writing) {
    return writing ? H5Gcreate2(parent, name, H5P_DEFAULT, H5P_DEFAULT, H5P_DEFAULT)
                   : open_child(parent, name, 0);
}
API int vna_h5_group_close(int64_t group) { return H5Gclose(group); }

API int64_t vna_h5_group_size(int64_t group) {
    H5G_info_t info;
    if (H5Gget_info(group, &info) < 0 || info.nlinks > 1024) return -1;
    return (int64_t)info.nlinks;
}

API int64_t vna_h5_name(int64_t group, uint64_t index, char *name, size_t capacity) {
    return H5Lget_name_by_idx(group, ".", H5_INDEX_NAME, H5_ITER_INC, index, name, capacity, H5P_DEFAULT);
}

static hid_t pair_type(hid_t field) {
    hid_t type = H5Tcreate(H5T_COMPOUND, sizeof(complex_pair));
    if (type >= 0 && (H5Tinsert(type, "r", HOFFSET(complex_pair, r), field) < 0 ||
                      H5Tinsert(type, "i", HOFFSET(complex_pair, i), field) < 0)) {
        H5Tclose(type);
        return -1;
    }
    return type;
}

static int number_kind(hid_t type) {
    H5T_class_t kind = H5Tget_class(type);
    if (kind == H5T_FLOAT || kind == H5T_INTEGER) return 1;
    if (kind == H5T_COMPOUND && H5Tget_nmembers(type) == 2) {
        int real = H5Tget_member_index(type, "r");
        int imag = H5Tget_member_index(type, "i");
        if (real >= 0 && imag >= 0 &&
            H5Tget_member_class(type, real) == H5T_FLOAT &&
            H5Tget_member_class(type, imag) == H5T_FLOAT) return 2;
    }
    return 0;
}

API int64_t vna_h5_vector(int64_t group, const char *name, double *values, size_t capacity, int *components) {
    hid_t data = open_child(group, name, 1);
    if (data < 0) return -1;
    hid_t space = H5Dget_space(data);
    hid_t type = H5Dget_type(data);
    hid_t plist = H5Dget_create_plist(data);
    int64_t result = -1;
    if (space >= 0 && type >= 0 && plist >= 0 && H5Sget_simple_extent_ndims(space) == 1 &&
        H5Pget_external_count(plist) == 0 && H5Pget_layout(plist) != H5D_VIRTUAL) {
        hssize_t points = H5Sget_simple_extent_npoints(space);
        int kind = number_kind(type);
        if (points >= 0 && points <= 2097152 && kind != 0) {
            if (values == NULL) {
                *components = kind;
                result = points;
            } else if (*components == kind && points == (hssize_t)capacity) {
                hid_t memory = kind == 2 ? pair_type(H5T_NATIVE_DOUBLE) : H5T_NATIVE_DOUBLE;
                if (memory >= 0 && (points == 0 || H5Dread(data, memory, H5S_ALL, H5S_ALL, H5P_DEFAULT, values) >= 0))
                    result = points;
                if (kind == 2 && memory >= 0) H5Tclose(memory);
            }
        }
    }
    if (plist >= 0) H5Pclose(plist);
    if (type >= 0) H5Tclose(type);
    if (space >= 0) H5Sclose(space);
    H5Dclose(data);
    return result;
}

API int64_t vna_h5_real_matrix(int64_t group, const char *name, double *values,
                               size_t capacity, uint64_t *dimensions) {
    hid_t data = open_child(group, name, 1);
    if (data < 0) return -1;
    hid_t space = H5Dget_space(data);
    hid_t type = H5Dget_type(data);
    hid_t plist = H5Dget_create_plist(data);
    int64_t result = -1;
    hsize_t shape[2] = {0, 1};
    int rank = space >= 0 ? H5Sget_simple_extent_ndims(space) : -1;
    if (type >= 0 && plist >= 0 && (rank == 1 || rank == 2) && number_kind(type) == 1 &&
        H5Pget_external_count(plist) == 0 && H5Pget_layout(plist) != H5D_VIRTUAL &&
        H5Sget_simple_extent_dims(space, shape, NULL) == rank) {
        hssize_t points = H5Sget_simple_extent_npoints(space);
        if (points > 0 && points <= 8000000) {
            if (values == NULL) {
                dimensions[0] = shape[0];
                dimensions[1] = shape[1];
                result = points;
            } else if ((uint64_t)points == capacity && dimensions[0] == shape[0] && dimensions[1] == shape[1] &&
                       H5Dread(data, H5T_NATIVE_DOUBLE, H5S_ALL, H5S_ALL, H5P_DEFAULT, values) >= 0) {
                result = points;
            }
        }
    }
    if (plist >= 0) H5Pclose(plist);
    if (type >= 0) H5Tclose(type);
    if (space >= 0) H5Sclose(space);
    H5Dclose(data);
    return result;
}

API int vna_h5_write_vector(int64_t group, const char *name, const double *values, size_t count, int components) {
    hsize_t dims[1] = {count};
    hid_t space = H5Screate_simple(1, dims, NULL);
    hid_t disk = components == 2 ? pair_type(H5T_IEEE_F64LE) : H5T_IEEE_F64LE;
    hid_t memory = components == 2 ? pair_type(H5T_NATIVE_DOUBLE) : H5T_NATIVE_DOUBLE;
    hid_t link = H5Pcreate(H5P_LINK_CREATE);
    int result = -1;
    if (space >= 0 && disk >= 0 && memory >= 0 && link >= 0 && H5Pset_char_encoding(link, H5T_CSET_UTF8) >= 0) {
        hid_t data = H5Dcreate2(group, name, disk, space, link, H5P_DEFAULT, H5P_DEFAULT);
        if (data >= 0) {
            result = count == 0 ? 0 : H5Dwrite(data, memory, H5S_ALL, H5S_ALL, H5P_DEFAULT, values);
            if (H5Dclose(data) < 0) result = -1;
        }
    }
    if (link >= 0) H5Pclose(link);
    if (components == 2) {
        if (memory >= 0) H5Tclose(memory);
        if (disk >= 0) H5Tclose(disk);
    }
    if (space >= 0) H5Sclose(space);
    return result;
}
