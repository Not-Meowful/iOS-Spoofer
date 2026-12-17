#ifndef Bridging_Header_h
#define Bridging_Header_h

#include <stdbool.h>

char* rs_set_location(const char* pairing_path, const char* host, double lat, double lon, bool jitter);
void rs_clear_location(void);
#ifndef Bridging_Header_h
#define Bridging_Header_h

#include <stdbool.h>

char* rs_set_location(const char* pairing_path, const char* host, double lat, double lon, bool jitter);
void rs_clear_location(void);
char* rs_get_status(void);
void rs_free_string(char* s);

#endif
void rs_free_string(char* s);

#endif
