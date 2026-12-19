// Self-checking testbench for digital_clock.
//
// The clock input toggles every 5 ns, so each rising edge is one
// "second" of clock time. The bench checks, in order:
//   reset          -> 00:00:00
//   59 ticks       -> 00:00:59
//   en low, 3 ticks-> 00:00:59 (enable really gates the count)
//   1 tick         -> 00:01:00 (seconds roll into minutes)
//   3540 ticks     -> 01:00:00 (minutes roll into hours)
//   61 ticks       -> 01:01:01
// and prints CLOCK TEST PASSED when every check holds.
module tb_digital_clock;
    reg        clk;
    reg        rst;
    reg        en;
    wire [5:0] sec;
    wire [5:0] min;
    wire [4:0] hr;
    integer    errors;

    digital_clock dut (.clk(clk), .rst(rst), .en(en),
                       .sec(sec), .min(min), .hr(hr));

    initial begin
        $dumpfile("dump.fst");
        $dumpvars(0, tb_digital_clock);
    end

    initial clk = 1'b0;
    always #5 clk = ~clk;

    task tick;
        begin
            @(posedge clk); #1;
        end
    endtask

    task ticks;
        input integer n;
        integer i;
        begin
            for (i = 0; i < n; i = i + 1) tick;
        end
    endtask

    task check;
        input [4:0] e_hr;
        input [5:0] e_min;
        input [5:0] e_sec;
        begin
            if (hr === e_hr && min === e_min && sec === e_sec) begin
                $display("check ok: %0d:%0d:%0d", hr, min, sec);
            end else begin
                errors = errors + 1;
                $display("CHECK FAILED: got %0d:%0d:%0d, expected %0d:%0d:%0d",
                         hr, min, sec, e_hr, e_min, e_sec);
            end
        end
    endtask

    initial begin
        errors = 0;
        rst = 1'b1;
        en  = 1'b1;
        #2;
        check(5'd0, 6'd0, 6'd0);   // async reset: 00:00:00
        rst = 1'b0;

        ticks(59);
        check(5'd0, 6'd0, 6'd59);  // 00:00:59

        en = 1'b0;
        ticks(3);
        check(5'd0, 6'd0, 6'd59);  // enable low: time holds
        en = 1'b1;

        tick;
        check(5'd0, 6'd1, 6'd0);   // 00:01:00

        ticks(3540);
        check(5'd1, 6'd0, 6'd0);   // 01:00:00

        ticks(61);
        check(5'd1, 6'd1, 6'd1);   // 01:01:01

        if (errors == 0)
            $display("CLOCK TEST PASSED: final time %0d:%0d:%0d", hr, min, sec);
        else
            $display("CLOCK TEST FAILED: %0d check(s) failed", errors);
        $finish;
    end
endmodule
