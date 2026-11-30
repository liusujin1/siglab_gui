#include <matio.h>
#include <stdint.h>
#include <string.h>

#ifdef VNA_FORMATS_STATIC
#define API
#else
#define API __declspec(dllexport)
#endif

API unsigned vna_format_abi(void) { return 4; }
API mat_t *vna_mat_open(const char *path) { return Mat_Open(path, MAT_ACC_RDONLY); }
API mat_t *vna_mat_create(const char *path) { return Mat_CreateVer(path, NULL, MAT_FT_MAT5); }
API int vna_mat_close(mat_t *file) { return Mat_Close(file); }
API matvar_t *vna_mat_next(mat_t *file) { return Mat_VarReadNext(file); }
API void vna_var_free(matvar_t *value) { Mat_VarFree(value); }
API const char *vna_var_name(const matvar_t *value) { return value->name; }
API int vna_var_class(const matvar_t *value) { return value->class_type; }
API int vna_var_rank(const matvar_t *value) { return value->rank; }
API const size_t *vna_var_dims(const matvar_t *value) { return value->dims; }
API int vna_var_complex(const matvar_t *value) { return value->isComplex; }
API int vna_var_type(const matvar_t *value) { return value->data_type; }
API size_t vna_var_bytes(const matvar_t *value) { return value->nbytes; }
API int vna_var_copy_bytes(const matvar_t *value, void *output, size_t count) {
    if (value->class_type != MAT_C_CHAR || count != value->nbytes ||
        (count && (!value->data || !output))) return -1;
    if (count) memcpy(output, value->data, count);
    return 0;
}
API size_t vna_var_fields(matvar_t *value) { return Mat_VarGetNumberOfFields(value); }
API const char *vna_var_field_name(matvar_t *value, size_t field) {
    char *const *names;
    if (!value || field >= Mat_VarGetNumberOfFields(value)) return NULL;
    names = Mat_VarGetStructFieldnames(value);
    return names ? names[field] : NULL;
}
API matvar_t *vna_var_field(matvar_t *value, const char *field, size_t index) {
    return Mat_VarGetStructFieldByName(value, field, index);
}
API matvar_t *vna_var_cell(matvar_t *value, size_t index) {
    if (index > INT32_MAX) return NULL;
    return Mat_VarGetCell(value, (int)index);
}

static double get_number(const void *pointer, enum matio_types type, size_t index) {
    if (!pointer) return 0;
    switch (type) {
    case MAT_T_DOUBLE: return ((const double *)pointer)[index];
    case MAT_T_SINGLE: return ((const float *)pointer)[index];
    case MAT_T_INT8: return ((const int8_t *)pointer)[index];
    case MAT_T_UINT8: case MAT_T_UTF8: return ((const uint8_t *)pointer)[index];
    case MAT_T_INT16: return ((const int16_t *)pointer)[index];
    case MAT_T_UINT16: case MAT_T_UTF16: return ((const uint16_t *)pointer)[index];
    case MAT_T_INT32: return ((const int32_t *)pointer)[index];
    case MAT_T_UINT32: case MAT_T_UTF32: return ((const uint32_t *)pointer)[index];
    case MAT_T_INT64: return (double)((const int64_t *)pointer)[index];
    case MAT_T_UINT64: return (double)((const uint64_t *)pointer)[index];
    default: return 0;
    }
}
API int vna_var_numbers(matvar_t *value, double *real, double *imaginary, size_t count) {
    size_t i, available = 1;
    const void *re = value->data, *im = NULL;
    for (i = 0; i < (size_t)value->rank; ++i) {
        if (value->dims[i] && available > SIZE_MAX / value->dims[i]) return -1;
        available *= value->dims[i];
    }
    if (count != available || (!value->data && count)) return -1;
    if (value->isComplex && value->data) {
        re = ((mat_complex_split_t *)value->data)->Re;
        im = ((mat_complex_split_t *)value->data)->Im;
    }
    for (i = 0; i < count; ++i) {
        real[i] = get_number(re, value->data_type, i);
        if (imaginary) imaginary[i] = get_number(im, value->data_type, i);
    }
    return 0;
}
API matvar_t *vna_new_numbers(const char *name, int rank, size_t *dims,
                            double *real, double *imaginary) {
    mat_complex_split_t split = {real, imaginary};
    return Mat_VarCreate(name, MAT_C_DOUBLE, MAT_T_DOUBLE, rank, dims,
                         imaginary ? (void *)&split : (void *)real,
                         imaginary ? MAT_F_COMPLEX : 0);
}
API matvar_t *vna_new_text(const char *name, uint16_t *text, size_t rows, size_t columns) {
    size_t dims[2] = {rows, columns};
    return Mat_VarCreate(name, MAT_C_CHAR, MAT_T_UTF16, 2, dims, text, 0);
}
API matvar_t *vna_new_struct_count(const char *name, int rank, size_t *dims, const char **fields, unsigned count) {
    return Mat_VarCreateStruct(name, rank, dims, fields, count);
}
API void vna_set_field(matvar_t *value, const char *field, size_t index, matvar_t *child) {
    Mat_VarSetStructFieldByName(value, field, index, child);
}
API int vna_mat_write(mat_t *file, matvar_t *value) {
    return Mat_VarWrite(file, value, MAT_COMPRESSION_ZLIB);
}
