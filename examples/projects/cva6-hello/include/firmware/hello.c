#define UART ((volatile unsigned char*)0x10000000UL)
#define DONE ((volatile unsigned int*)0x20000000UL)
static void puts_(const char*s){while(*s){*UART=*s++; for(volatile int d=0;d<5;d++);}}
static long fib(long n){return n<2?n:fib(n-1)+fib(n-2);}
int main(void){
  puts_("Hello from CVA6! fib(12) = ");
  long v=fib(12); char buf[24]; int i=0;
  if(v==0)buf[i++]='0';
  char rev[24]; int j=0; while(v>0){rev[j++]='0'+v%10;v/=10;}
  while(j>0)buf[i++]=rev[--j];
  buf[i++]='\n'; buf[i]=0; puts_(buf);
  *DONE=1; return 0;
}
